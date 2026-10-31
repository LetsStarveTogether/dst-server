use super::*;
use crate::{
    policy::{Action, Inputs, ModSource, StopReason},
    settings::ClusterConfig,
};
use std::{fs, os::unix::fs::MetadataExt};

fn room_request(request: Request) -> Envelope {
    Envelope::new(Target::Room, request).unwrap()
}

fn configure_request(configuration: &Value) -> Envelope {
    room_request(Request::Configure {
        configuration: Box::new(crate::ClusterConfig::from_value(configuration.clone()).unwrap()),
        replace_permissions: false,
    })
}

#[tokio::test]
async fn queries_read_the_open_room_while_a_writer_holds_its_lock() {
    let directory = tempfile::tempdir().unwrap();
    let cluster = directory.path().join("cluster");
    fs::create_dir_all(cluster.join("Master")).unwrap();
    fs::write(cluster.join("cluster.ini"), "").unwrap();
    fs::write(
        cluster.join("Master/server.ini"),
        "[SHARD]\nis_master=true\n",
    )
    .unwrap();
    fs::write(cluster.join("adminlist.txt"), "KU_ADMIN\n").unwrap();
    fs::write(
        cluster.join(crate::files::STATE_FILE),
        r#"{"template":"original"}"#,
    )
    .unwrap();
    let room = Room::open(
        &cluster,
        "game",
        DriverOptions::default(),
        EventHub::default(),
        Default::default(),
    )
    .unwrap();
    let controller = test_controller(room.clone());
    fs::rename(&cluster, directory.path().join("moved")).unwrap();

    let (locked, wait_for_lock) = oneshot::channel();
    let (done, wait_for_queries) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        room.with_lock(|_| {
            locked.send(()).unwrap();
            wait_for_queries
                .recv_timeout(Duration::from_secs(5))
                .context("a query waited for the room writer")
        })
    });
    wait_for_lock.await.unwrap();
    for (request, pointer, expected) in [
        (Request::Status {}, "/phase", json!("stopped")),
        (
            Request::ReadConfiguration {},
            "/template",
            json!("original"),
        ),
        (
            Request::ReadPermissions {},
            "/adminlist",
            json!(["KU_ADMIN"]),
        ),
        (
            Request::IsAdmin {
                userid: "KU_ADMIN".into(),
            },
            "",
            json!(true),
        ),
        (Request::Blocklist {}, "", json!([])),
    ] {
        let response = controller
            .invoke(room_request(request))
            .await
            .and_then(RoomReply::into_value)
            .unwrap();
        assert_eq!(response.pointer(pointer), Some(&expected));
    }
    let _ = done.send(());
    writer.join().unwrap().unwrap();
}

#[tokio::test]
async fn room_replacement_keeps_configuration_on_the_open_room_and_blocks_launches() {
    let directory = tempfile::tempdir().unwrap();
    let cluster = directory.path().join("cluster");
    let moved = directory.path().join("moved");
    let create = |shard: &str| {
        fs::create_dir_all(cluster.join(shard)).unwrap();
        fs::write(cluster.join("cluster.ini"), "").unwrap();
        fs::write(
            cluster.join(shard).join("server.ini"),
            "[SHARD]\nis_master=true\n",
        )
        .unwrap();
    };
    create("Original");
    let room = Room::open(
        &cluster,
        "/bin/true",
        DriverOptions::default(),
        EventHub::default(),
        Default::default(),
    )
    .unwrap();
    let topology = room.launch_topology().unwrap();
    fs::rename(&cluster, &moved).unwrap();
    create("Replacement");

    let error = room
        .while_stopped()
        .await
        .unwrap()
        .spawn_driver(
            &topology,
            "Original",
            &ulid::Ulid::generate().to_string(),
            vec![],
        )
        .err()
        .unwrap();
    assert!(error.message.contains("room directory changed"), "{error}");

    let request = configure_request(&json!({"shards":{"Edited":{"settings":{"is_master":true}}}}));
    room.invoke(request).await.unwrap();
    assert!(moved.join("Edited/server.ini").is_file());
    assert!(!cluster.join("Edited").exists());
    assert_eq!(room.status().master, "Edited");

    let error = preloader::catalog(room.clone(), Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(error.message.contains("room directory changed"), "{error}");
    let error = room
        .invoke(room_request(Request::Start {}))
        .await
        .unwrap_err();
    assert!(error.message.contains("room directory changed"), "{error}");
    assert_eq!(room.status().phase, Phase::Stopped);
    assert!(!moved.join("Edited/dst_server_driver.json").exists());
    assert!(!cluster.join("mods").exists());
}

#[tokio::test]
async fn request_history_survives_wait_timeout_and_keeps_start_parent_and_privacy() {
    for traces in [false, true] {
        let telemetry = crate::telemetry::TelemetryConfig {
            traces: traces.then(|| crate::telemetry::ExportConfig {
                endpoint: "http://127.0.0.1:1".into(),
                export_timeout: Duration::from_millis(30),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (_directory, _cluster, controller) = running_controller_with(telemetry).await;
        let mut events = controller
            .room
            .local_log()
            .events
            .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
        let error = controller
            .invoke(Envelope {
                target: Target::Shard("Master".into()),
                request: Request::Evaluate {
                    source: "slow".into(),
                },
                timeout: Some(0.01),
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unknown);
        wait_for(|| controller.operations.lock().unwrap().current.is_none()).await;
        let records = events.drain();
        let operations: Vec<_> = records
            .iter()
            .filter(|record| {
                record["event_name"] == "dst.server.operation"
                    && record["body"]["method"] == "evaluate"
            })
            .collect();
        assert_eq!(operations.len(), 4);
        let parent = &operations[0]["attributes"]["dst.operation.id"];
        let child = &operations[1]["attributes"]["dst.operation.id"];
        assert_ne!(parent, child);
        assert_eq!(
            operations[1]["attributes"]["dst.operation.parent_id"],
            *parent
        );
        assert_eq!(operations[2]["attributes"]["dst.operation.id"], *child);
        assert_eq!(operations[3]["attributes"]["dst.operation.id"], *parent);
        assert!(
            operations[2..]
                .iter()
                .all(|record| record["body"]["outcome"] == "completed")
        );
        let uids: BTreeSet<_> = operations
            .iter()
            .map(|record| record["attributes"]["log.record.uid"].as_str().unwrap())
            .collect();
        assert_eq!(uids.len(), 4);
        for record in &operations {
            assert_eq!(record.get("trace_id").is_some(), traces);
            let log: crate::telemetry::LogEvent =
                serde_json::from_value((*record).clone()).unwrap();
            let native = log.to_otlp().unwrap();
            assert_eq!(native.trace_id.len(), if traces { 16 } else { 0 });
            assert_eq!(native.span_id.len(), if traces { 8 } else { 0 });
        }
        if traces {
            assert_eq!(operations[0]["trace_id"], operations[1]["trace_id"]);
            assert_ne!(operations[0]["span_id"], operations[1]["span_id"]);
        }
        controller
            .invoke(
                Envelope::new(
                    Target::Shard("Master".into()),
                    Request::Evaluate {
                        source: "PRIVATE_CODE_TOKEN".into(),
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();
        controller.stop(None, None, None).await.unwrap();
        let mut configuration = controller
            .room
            .with_lock(|lock| Ok(ClusterConfig::load(lock)?.into_value()))
            .unwrap();
        configuration["settings"]["cluster_name"] = json!("PRIVATE_CONFIGURATION_TOKEN");
        controller
            .invoke(configure_request(&configuration))
            .await
            .unwrap();
        controller
            .invoke(room_request(Request::Start {}))
            .await
            .unwrap();
        let start_id = controller
            .pending_start
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .id
            .clone();
        controller
            .invoke(room_request(Request::Ban {
                userid: "KU_TEST".into(),
                seconds: None,
            }))
            .await
            .unwrap();
        assert_eq!(
            controller
                .pending_start
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .id,
            start_id
        );
        let records = events.drain();
        let safe: Vec<_> = records
            .iter()
            .filter(|record| record["event_name"] == "dst.server.operation")
            .collect();
        assert!(!json!(safe).to_string().contains("PRIVATE_"));
        let player_records: Vec<_> = safe
            .iter()
            .filter(|record| record["body"].get("target_userid").is_some())
            .collect();
        assert_eq!(player_records.len(), 4);
        assert!(
            player_records
                .iter()
                .all(|record| record["body"]["method"] == "ban"
                    && record["body"]["target_userid"] == "KU_TEST")
        );
        assert!(safe.iter().any(
            |record| record["attributes"]["dst.operation.id"] == start_id
                && record["body"]["outcome"] == "authorized"
        ));
        controller
            .action(Action::Start, controller.interrupted.subscribe())
            .await
            .unwrap();
        let records = events.drain();
        let policy = records
            .iter()
            .find(|record| {
                record["event_name"] == "dst.server.operation"
                    && record["attributes"]["dst.operation.layer"] == "policy"
            })
            .unwrap();
        assert_eq!(policy["attributes"]["dst.operation.parent_id"], start_id);
        assert!(
            records
                .iter()
                .any(|record| record["attributes"]["dst.operation.parent_id"]
                    == policy["attributes"]["dst.operation.id"]
                    && record["body"]["outcome"] == "ready")
        );
        for expected in [true, false] {
            assert!(matches!(
                controller
                    .invoke(room_request(Request::Kick {
                        userid: "KU_TEST".into()
                    }))
                    .await
                    .unwrap(),
                RoomReply::Bool(kicked) if kicked == expected
            ));
            assert!(
                events
                    .drain()
                    .iter()
                    .any(|record| record["event_name"] == "dst.admin.operation"
                        && record["body"]["result"] == expected)
            );
        }
        controller.room.shutdown_priority().await.unwrap();
        controller.room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn policy_interruption_finishes_its_parent_before_the_retained_room_result() {
    let (_directory, _cluster, controller) = running_controller().await;
    let action = enable_idle_regeneration(&controller).await;
    let mut events = controller
        .room
        .local_log()
        .events
        .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
    let running = controller.clone();
    let interrupted = controller.interrupted.subscribe();
    let task = tokio::spawn(async move { running.action(action, interrupted).await });
    wait_for(|| {
        controller
            .room
            .status()
            .operations
            .current
            .as_ref()
            .is_some_and(|operation| operation.method == "regenerate")
    })
    .await;
    controller
        .interrupted
        .send_modify(|revision| *revision += 1);
    assert_eq!(task.await.unwrap().unwrap_err().code, ErrorCode::Unknown);
    wait_for(|| controller.room.status().operations.current.is_none()).await;
    let records = events.drain();
    let finished: Vec<_> = records
        .iter()
        .filter(|record| {
            record["event_name"] == "dst.server.operation" && record["body"]["phase"] == "finished"
        })
        .collect();
    assert_eq!(finished.len(), 2);
    assert_eq!(finished[0]["attributes"]["dst.operation.layer"], "policy");
    assert_eq!(finished[0]["body"]["outcome"], "unknown");
    assert_eq!(
        finished[1]["attributes"]["dst.operation.parent_id"],
        finished[0]["attributes"]["dst.operation.id"]
    );
    assert_eq!(finished[1]["body"]["outcome"], "completed");
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn health_cleanup_keeps_its_parent_and_first_trigger_when_tick_is_aborted() {
    let (_directory, cluster, controller) = running_controller().await;
    fs::write(cluster.join("unhealthy"), "").unwrap();
    *controller.unhealthy.lock().unwrap() = Some((
        controller.health_generations(),
        Instant::now() - Duration::from_secs(301),
    ));
    let mut events = controller
        .room
        .local_log()
        .events
        .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
    let running = controller.clone();
    let tick = tokio::spawn(async move { running.tick().await });
    let mut records = Vec::new();
    let parent = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            records.extend(events.drain());
            if let Some(record) = records.iter().find(|record| {
                record["event_name"] == "dst.server.operation"
                    && record["attributes"]["dst.operation.source"] == "health"
                    && record["attributes"]["dst.operation.layer"] == "policy"
            }) {
                break record["attributes"]["dst.operation.id"].clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tick.abort();
    let _ = tick.await;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            records.extend(events.drain());
            if records.iter().any(|record| {
                record["attributes"]["dst.operation.id"] == parent
                    && record["body"]["phase"] == "finished"
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let child = records
        .iter()
        .find(|record| {
            record["event_name"] == "dst.server.operation"
                && record["attributes"]["dst.operation.parent_id"] == parent
        })
        .unwrap();
    let failure = controller.room.last_failure().unwrap();
    assert_eq!(
        failure.trigger.operation_id.as_deref(),
        child["attributes"]["dst.operation.id"].as_str()
    );
    assert!(failure.complete);
    assert!(
        controller
            .room
            .driver_states()
            .values()
            .all(|state| !state.running)
    );
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn health_timeout_uses_the_room_scope_and_retains_cleanup() {
    for scenario in ["runtime", "missing_runtime", "protocol"] {
        let (_directory, cluster, controller) = running_controller().await;
        let hold = cluster.join("Caves/hold-health");
        fs::write(&hold, "").unwrap();
        if scenario == "missing_runtime" {
            fs::write(cluster.join("Master/reload-during-health"), "").unwrap();
        } else if scenario == "protocol" {
            write_marker(&cluster.join("Master/shutdown-mode"), "protocol");
        }
        *controller.unhealthy.lock().unwrap() = Some((
            controller.health_generations(),
            Instant::now() - Duration::from_secs(301),
        ));
        let running = controller.clone();
        let tick = tokio::spawn(async move { running.tick().await });
        wait_for(|| {
            cluster.join("Caves/health-waiting").exists()
                && controller
                    .room
                    .driver_states()
                    .values()
                    .all(|state| state.ready)
        })
        .await;
        if scenario == "missing_runtime" {
            assert!(controller.room.driver_states()["Master"].runtime.is_none());
            fs::remove_file(hold).unwrap();
            tick.await.unwrap().unwrap();
            assert!(controller.room.last_failure().is_none());
            controller.room.shutdown_priority().await.unwrap();
            continue;
        }
        tokio::time::timeout(Duration::from_secs(7), async {
            while controller.room.last_failure().is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        tick.abort();
        assert!(tick.await.unwrap_err().is_cancelled());
        fs::remove_file(hold).unwrap();
        let cleanup = controller.room.wait_fault_cleanup().await;
        assert_eq!(cleanup.is_ok(), scenario != "protocol");
        let failure = controller.room.last_failure().unwrap();
        assert!(failure.complete);
        assert!(failure.shards["Caves"].failed);
        assert_eq!(failure.shards["Master"].failed, scenario == "protocol");
        assert_eq!(failure.trigger.command.as_deref(), Some("health"));
        assert_eq!(
            matches!(failure.classification, recovery::Failure::Retryable),
            scenario == "runtime",
            "{scenario}"
        );
        if scenario != "runtime" {
            assert!(matches!(failure.classification, recovery::Failure::Unknown));
        }
        assert!(!matches!(
            controller.recovery().unwrap(),
            recovery::RecoveryState::Used { .. }
        ));
        assert!(
            controller
                .room
                .driver_states()
                .values()
                .all(|state| !state.running)
        );
        controller.room.close_telemetry().await.unwrap();
    }
}

async fn reopened_controller(retryable: bool) -> (tempfile::TempDir, PathBuf, Arc<Controller>) {
    let (directory, cluster, controller) = running_controller().await;
    if retryable {
        write_marker(&cluster.join("Caves/fault-mode"), "exit");
        wait_for(|| controller.room.requires_container_restart()).await;
        let _ = controller.room.wait_fault_cleanup().await;
        assert!(matches!(
            controller.room.last_failure().unwrap().classification,
            recovery::Failure::Retryable
        ));
    }
    for name in ["Master", "Caves"] {
        let saved = cluster.join(name).join(format!("save/session/S_{name}"));
        fs::create_dir_all(&saved).unwrap();
        fs::write(saved.join("0000000001"), "world").unwrap();
    }
    if retryable {
        controller.room.close_telemetry().await.unwrap();
    }
    drop(controller);
    wait_for(|| crate::files::RoomLock::try_acquire(&cluster).is_ok()).await;
    let room = Room::open(
        &cluster,
        directory.path().join("install/bin64/game.py"),
        DriverOptions::default(),
        EventHub::default(),
        Default::default(),
    )
    .unwrap();
    assert!(room.driver_states().is_empty());
    (directory, cluster, test_controller(room))
}

#[tokio::test]
async fn new_room_maintenance_and_stop_preserve_the_previous_run() {
    for retryable in [false, true] {
        for operation in ["mods", "stop", "service", "kill", "persist", "begin-failed"] {
            let (_directory, cluster, controller) = reopened_controller(retryable).await;
            let before = controller.room.with_lock(|lock| lock.read_state()).unwrap();
            let context = OperationContext::new(Source::Signal, Layer::Policy, None);
            match operation {
                "mods" => {
                    fs::write(
                        cluster.join("mods/dedicated_server_mods_setup.lua"),
                        "print('setup')\n",
                    )
                    .unwrap();
                    controller.initialize().unwrap();
                    assert_eq!(
                        controller.policy_state().unwrap().mods.phase,
                        ModPhase::Pending
                    );
                    controller.tick().await.unwrap();
                    wait_for(|| controller.mutation.available_permits() == 1).await;
                    assert_eq!(
                        fs::read_to_string(cluster.join("mods/downloads")).unwrap(),
                        "download\n"
                    );
                }
                "stop" => {
                    controller.stop(None, None, None).await.unwrap();
                }
                "service" => {
                    let deadlines = ShutdownDeadlines::new(Instant::now());
                    controller.closing.store(true, Ordering::Release);
                    controller.room.begin_service_shutdown(deadlines);
                    controller
                        .shutdown_game(Some(deadlines), &context)
                        .await
                        .unwrap();
                }
                "kill" => {
                    controller
                        .invoke(room_request(Request::Kill {}))
                        .await
                        .unwrap();
                    assert!(controller.room.requires_container_restart());
                }
                "persist" => {
                    controller.room.finish_failure().unwrap();
                }
                "begin-failed" => {
                    let blocked_write = cluster.join("trash/server.ini");
                    fs::create_dir_all(cluster.join("trash")).unwrap();
                    fs::create_dir(&blocked_write).unwrap();
                    assert!(
                        controller
                            .room
                            .invoke(room_request(Request::Start {}))
                            .await
                            .is_err()
                    );
                    fs::remove_dir(blocked_write).unwrap();
                    controller.room.finish_failure().unwrap();
                }
                _ => unreachable!(),
            }
            let after = controller.room.with_lock(|lock| lock.read_state()).unwrap();
            for key in ["agent_run", "recovery"] {
                assert_eq!(
                    after.get(key),
                    before.get(key),
                    "{operation}, retryable={retryable}"
                );
            }
            assert!(!cluster.join("Master/catalog-calls").exists());
            controller.room.close_telemetry().await.unwrap();
        }
    }
}

#[tokio::test]
async fn catalog_cancellation_preserves_unowned_run() {
    for retryable in [false, true] {
        let (_directory, cluster, controller) = reopened_controller(retryable).await;
        seed_decode(&controller, 1, true);
        fs::write(cluster.join("Master/hold-catalog"), "").unwrap();
        let copy = controller.clone();
        let starting = tokio::spawn(async move { copy.start(None).await });
        let waiting = cluster.join("Master/catalog-waiting");
        wait_for(|| waiting.exists()).await;
        let pid: i32 = fs::read_to_string(waiting).unwrap().parse().unwrap();
        let before = controller.room.with_lock(|lock| lock.read_state()).unwrap();
        controller.closing.store(true, Ordering::Release);
        let mut deadlines = ShutdownDeadlines::new(Instant::now());
        deadlines.handoff = Instant::now() + Duration::from_millis(80);
        controller.room.begin_service_shutdown(deadlines);
        let context = OperationContext::new(Source::Signal, Layer::Policy, None);
        tokio::time::timeout(
            Duration::from_secs(3),
            controller.shutdown_game(Some(deadlines), &context),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(starting.await.unwrap().unwrap_err().is_shutdown());
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        let after = controller.room.with_lock(|lock| lock.read_state()).unwrap();
        assert_eq!(after.get("agent_run"), before.get("agent_run"));
        assert_eq!(after["recovery"], before["recovery"]);
        controller.room.close_telemetry().await.unwrap();
    }
}

async fn failed_controller() -> (tempfile::TempDir, PathBuf, Arc<Controller>) {
    let (directory, cluster, controller) = running_controller().await;
    controller.stop(None, None, None).await.unwrap();
    for name in ["Master", "Caves"] {
        let saved = cluster.join(name).join(format!("save/session/S_{name}"));
        fs::create_dir_all(&saved).unwrap();
        fs::write(
            cluster.join(name).join("save/shardindex"),
            format!(r#"return {{session_id="S_{name}",server={{}}}}"#),
        )
        .unwrap();
        for id in [52, 54] {
            fs::write(saved.join(format!("{id:010}")), "world").unwrap();
        }
    }
    (directory, cluster, controller)
}

fn seed_decode(controller: &Controller, id: u64, repeat: bool) {
    let failure = recovery::Failure::LoadFailure {
        shards: [(
            "Master".into(),
            recovery::FailedLoad {
                session_id: "S_Master".into(),
                world_file: format!("session/S_Master/{id:010}"),
            },
        )]
        .into(),
    };
    controller
        .room
        .with_lock(|lock| {
            recovery::observe_failure(lock, &failure)?;
            if repeat {
                recovery::observe_failure(lock, &failure)?;
            }
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn only_repeated_decode_failures_request_catalogs_and_retain_native_errors() {
    for repeat in [false, true] {
        let (_directory, cluster, controller) = failed_controller().await;
        seed_decode(&controller, 54, repeat);
        fs::write(cluster.join("catalog-fail-after"), "0").unwrap();
        let result = controller.recover(None).await;
        if repeat {
            assert_eq!(result.unwrap_err().details()["reason"], "missing_session");
        } else {
            result.unwrap();
        }
        assert_eq!(cluster.join("Master/catalog-calls").exists(), repeat);
        assert!(!matches!(
            controller.recovery().unwrap(),
            recovery::RecoveryState::Used { .. }
        ));
    }
}

#[tokio::test]
async fn restart_after_an_ordinary_crash_starts_the_world_without_catalogs() {
    let (_directory, cluster, controller) = reopened_controller(true).await;
    fs::remove_file(cluster.join("Caves/fault-mode")).unwrap();
    fs::write(cluster.join("catalog-fail-after"), "0").unwrap();
    controller.start(None).await.unwrap();
    assert_eq!(controller.room.status().phase, Phase::Running);
    for name in ["Master", "Caves"] {
        assert!(!cluster.join(name).join("catalog-calls").exists());
    }
    assert_eq!(controller.recovery().unwrap(), Default::default());
    controller.stop(None, None, None).await.unwrap();
}

#[tokio::test]
async fn scheduled_opening_checks_confirmed_files_against_current_saves() {
    let (_directory, cluster, controller) = failed_controller().await;
    seed_decode(&controller, 54, true);
    controller
        .room
        .with_lock(|lock| one_hour_window(180).save(lock))
        .unwrap();
    controller.tick().await.unwrap();
    assert!(!cluster.join("Master/catalog-calls").exists());
    fs::write(
        cluster.join("Master/save/session/S_Master/0000000055"),
        "player progress",
    )
    .unwrap();
    controller
        .room
        .with_lock(|lock| one_hour_window(-30).save(lock))
        .unwrap();
    controller.tick().await.unwrap();
    wait_for(|| controller.room.status().phase == Phase::Running).await;
    assert_eq!(*controller.exit.borrow(), None);
    assert_eq!(
        controller.recovery().unwrap(),
        recovery::RecoveryState::Clear {}
    );
    assert!(!cluster.join("Master/catalog-calls").exists());
    assert!(
        cluster
            .join("Master/save/session/S_Master/0000000055")
            .exists()
    );
}

#[tokio::test]
async fn misplaced_shard_stops_before_recovery_or_world_start() {
    for repeated in [false, true] {
        let (_directory, cluster, controller) = failed_controller().await;
        seed_decode(&controller, 54, repeated);
        let before = controller.recovery().unwrap();
        let marker = cluster.join("trash/server.ini");
        fs::create_dir(cluster.join("trash")).unwrap();
        fs::write(&marker, "operator configuration").unwrap();
        let error = controller.start(None).await.unwrap_err();
        assert!(error.message.contains(marker.to_str().unwrap()), "{error}");
        assert_eq!(*controller.exit.borrow(), Some(CONFIG_EXIT_STATUS));
        assert_eq!(controller.recovery().unwrap(), before);
        assert!(!cluster.join("Master/catalog-calls").exists());
    }
}

#[tokio::test]
async fn service_closing_during_catalog_does_not_change_the_rollback() {
    let (_directory, cluster, controller) = failed_controller().await;
    seed_decode(&controller, 54, true);
    fs::write(cluster.join("Master/hold-catalog"), "").unwrap();
    let before = controller.recovery().unwrap();
    let copy = controller.clone();
    let starting = tokio::spawn(async move { copy.start(None).await });
    wait_for(|| cluster.join("Master/catalog-waiting").exists()).await;
    controller.closing.store(true, Ordering::Release);
    controller
        .room
        .begin_service_shutdown(ShutdownDeadlines::new(Instant::now()));
    assert!(starting.await.unwrap().unwrap_err().is_shutdown());
    assert_eq!(controller.recovery().unwrap(), before);
    assert!(!cluster.join("Caves/catalog-calls").exists());
}

#[tokio::test]
async fn kill_interrupts_recovery_and_reaps_the_preloader_before_replying() {
    let (_directory, cluster, controller) = failed_controller().await;
    seed_decode(&controller, 54, true);
    fs::write(cluster.join("Master/hold-catalog"), "").unwrap();
    let before = controller.recovery().unwrap();
    controller.tick().await.unwrap();
    let waiting = cluster.join("Master/catalog-waiting");
    wait_for(|| waiting.exists()).await;
    let pid = fs::read_to_string(waiting).unwrap().parse().unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        controller.invoke(room_request(Request::Kill {})),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(result.into_stopped().unwrap().force_requested);
    assert!(controller.room.requires_container_restart());
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(controller.recovery().unwrap(), before);
    assert!(!cluster.join("Caves/catalog-calls").exists());
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn service_cancellation_after_rollback_cannot_rearm_it_across_reopen() {
    let (directory, cluster, controller) = failed_controller().await;
    controller
        .room
        .with_lock(|lock| {
            lock.update_state(|doc| {
                doc.insert("recovery".into(), json!({"used":true}));
                Ok(())
            })
        })
        .unwrap();
    let held = cluster.join("Caves/hold-runtime");
    fs::write(&held, "").unwrap();
    let copy = controller.clone();
    let starting = tokio::spawn(async move { copy.start(None).await });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !cluster.join("Caves/runtime-waiting").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(controller.room.status().phase, Phase::Starting);
    assert!(matches!(
        controller.recovery().unwrap(),
        recovery::RecoveryState::Used { .. }
    ));
    let mut deadlines = ShutdownDeadlines::new(Instant::now());
    deadlines.handoff = Instant::now() + Duration::from_millis(80);
    controller.closing.store(true, Ordering::Release);
    controller.room.begin_service_shutdown(deadlines);
    let copy = controller.clone();
    let shutting = tokio::spawn(async move {
        let context = OperationContext::new(Source::Signal, Layer::Policy, None);
        copy.shutdown_game(Some(deadlines), &context).await
    });
    wait_for(|| controller.room.status().phase == Phase::Stopping).await;
    fs::remove_file(held).unwrap();
    let error = tokio::time::timeout(Duration::from_secs(3), starting)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Unknown);
    tokio::time::timeout(Duration::from_secs(3), shutting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!controller.room.requires_container_restart());
    assert!(matches!(
        controller.recovery().unwrap(),
        recovery::RecoveryState::Used { .. }
    ));
    controller.room.close_telemetry().await.unwrap();
    drop(controller);
    wait_for(|| crate::files::RoomLock::try_acquire(&cluster).is_ok()).await;
    let room = Room::open(
        &cluster,
        directory.path().join("install/bin64/game.py"),
        DriverOptions::default(),
        EventHub::default(),
        Default::default(),
    )
    .unwrap();
    let controller = test_controller(room);
    controller.recover(None).await.unwrap();
    assert!(matches!(
        controller.recovery().unwrap(),
        recovery::RecoveryState::Used { .. }
    ));
    assert!(!cluster.join("Master/catalog-calls").exists());
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn gentleman_shutdown_warns_only_occupied_rooms_and_saves_each_shard_once() {
    let literal = " 维护 ";
    let interval = 0.5;
    let delay = 1.25;
    let records = |path: PathBuf| {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    for occupied in [
        None,
        Some((
            r#"{"player_count":1}"#,
            "{{维护}} {remaining} / {minutes} / {when}",
            [
                "{维护} 2 / 1 / 将在2秒后",
                "{维护} 1 / 1 / 将在1秒后",
                "{维护} 1 / 1 / 将在1秒后",
            ],
        )),
        Some((r#"{"client_count":1}"#, literal, [literal; 3])),
    ] {
        let (_directory, cluster, controller) = running_controller().await;
        let request = if let Some((presence, message, _)) = occupied {
            fs::write(cluster.join("Caves/presence.json"), presence).unwrap();
            Request::GentlemanShutdown {
                message: message.into(),
                interval,
                delay,
            }
        } else {
            Request::gentleman_shutdown()
        };
        let stopped = tokio::time::timeout(
            Duration::from_secs(3),
            controller.invoke(room_request(request)),
        )
        .await
        .unwrap()
        .and_then(RoomReply::into_stopped)
        .unwrap();
        assert!(stopped.confirmed(false));
        assert_eq!(stopped.shards.len(), 2);
        assert_eq!(controller.room.status().phase, Phase::Stopped);
        assert_eq!(*controller.exit.borrow(), Some(0));

        let announcements = cluster.join("announcements");
        let first = if let Some((_, _, expected)) = occupied {
            let notices = records(announcements);
            assert_eq!(notices.len(), expected.len());
            let first = notices[0]["time"].as_f64().unwrap();
            for (index, (notice, message)) in notices.iter().zip(expected).enumerate() {
                assert_eq!(notice["message"], message);
                assert_eq!(notice["count"], 1);
                let due = index as f64 * interval;
                let elapsed = notice["time"].as_f64().unwrap() - first;
                assert!((due - 0.01..delay).contains(&elapsed), "{elapsed}");
            }
            Some(first)
        } else {
            assert!(!announcements.exists());
            None
        };
        for shard in ["Master", "Caves"] {
            let events = records(cluster.join(shard).join("native-times.jsonl"));
            let lifecycle: Vec<_> = events
                .iter()
                .map(|event| event["event"].as_str().unwrap())
                .collect();
            assert_eq!(lifecycle, ["start", "shutdown", "shutdown_save"]);
            if let Some(first) = first {
                assert!(events[1]["time"].as_f64().unwrap() - first >= delay - 0.01);
            }
        }
        controller.room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn gentleman_shutdown_requires_current_reliable_presence_and_an_accepted_first_notice() {
    let (_directory, cluster, controller) = running_controller().await;
    let announcements = cluster.join("announcements");
    let reject = async |presence: &str| {
        fs::write(cluster.join("Caves/presence.json"), presence).unwrap();
        let request = room_request(Request::gentleman_shutdown());
        tokio::time::timeout(Duration::from_secs(3), controller.invoke(request))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(controller.room.status().phase, Phase::Running);
        assert_eq!(*controller.exit.borrow(), None);
    };
    for presence in [r#"{"reliable":false}"#, r#"{"session_id":"old-world"}"#] {
        reject(presence).await;
        assert!(!announcements.exists());
    }
    fs::write(
        cluster.join("announce-response.json"),
        r#"{"ok":true,"data":false}"#,
    )
    .unwrap();
    reject(r#"{"client_count":1}"#).await;
    let notice: Value = serde_json::from_str(&fs::read_to_string(announcements).unwrap()).unwrap();
    assert_eq!(notice["message"], "同志们，120 秒后关服维护啦 (｡･ω･)ﾉ");
    for shard in ["Master", "Caves"] {
        assert_eq!(
            fs::read_to_string(cluster.join(shard).join("native-lifecycle")).unwrap(),
            "start\n"
        );
    }
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn accepted_stop_intents_survive_service_shutdown_before_the_worker_runs() {
    for request in stopping_requests(None) {
        let (_directory, cluster, controller) = running_controller().await;
        let updating = matches!(request, Request::UpdateMods { .. });
        let mut records = controller
            .room
            .local_log()
            .events
            .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
        let mut invocation = Box::pin(controller.invoke(room_request(request)));
        assert!(futures::poll!(&mut invocation).is_pending());
        let accepted = controller
            .operations
            .lock()
            .unwrap()
            .current
            .clone()
            .unwrap();
        assert!(
            records
                .drain()
                .iter()
                .any(|record| record["body"]["phase"] == "accepted"
                    && record["attributes"]["dst.operation.id"] == accepted.id)
        );
        controller.closing.store(true, Ordering::Release);
        controller.pending_start.lock().unwrap().take();
        let mut deadlines = ShutdownDeadlines::new(Instant::now());
        deadlines.notice = Instant::now() + model::NOTICE_SEND_TIMEOUT + Duration::from_millis(80);
        controller.room.begin_service_shutdown(deadlines);
        let error = tokio::time::timeout(Duration::from_secs(2), &mut invocation)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unknown);
        let context = OperationContext::new(Source::Signal, Layer::Policy, None);
        tokio::time::timeout(
            Duration::from_secs(2),
            controller.shutdown_game(Some(deadlines), &context),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            !cluster.join("announcements").exists(),
            "accepted None must survive the Controller-to-Room handoff"
        );
        for shard in ["Master", "Caves"] {
            assert_eq!(
                fs::read_to_string(cluster.join(shard).join("native-lifecycle")).unwrap(),
                "start\nshutdown\nshutdown_save\n"
            );
        }
        let completed = controller.operations.lock().unwrap().last.clone().unwrap();
        assert_eq!(completed.id, accepted.id);
        assert_eq!(completed.error, Some(ErrorCode::Unknown));
        let records = records.drain();
        assert!(
            records
                .iter()
                .any(|record| record["body"]["reason"] == "explicit_none")
        );
        assert!(
            records
                .iter()
                .any(|record| record["body"]["phase"] == "finished"
                    && record["attributes"]["dst.operation.id"] == accepted.id
                    && record["body"]["error_code"] == "unknown")
        );
        assert_eq!(controller.policy_state().unwrap().mods.manual, updating);
        if updating {
            assert_eq!(
                controller.policy_state().unwrap().mods.phase,
                ModPhase::Pending
            );
        }
        controller.room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn closing_allows_room_and_shard_status_and_preserves_other_rejections() {
    let (_directory, cluster, controller) = running_controller().await;
    controller
        .room
        .with_lock(|lock| one_hour_window(-30).save(lock))
        .unwrap();
    let before = controller.status().unwrap();
    controller.request_exit(0);
    controller
        .room
        .begin_service_shutdown(ShutdownDeadlines::new(Instant::now()));
    let state = cluster.join(crate::files::STATE_FILE);
    let saved = fs::read(&state).unwrap();
    fs::write(&state, "{").unwrap();
    let RoomReply::Game(room) = controller
        .invoke(room_request(Request::Status {}))
        .await
        .unwrap()
    else {
        panic!("expected game status");
    };
    assert!(!room.agent.ready);
    assert_eq!(room.agent.control, before.agent.control);
    let shard = controller
        .invoke(Envelope::new(Target::Shard("Master".into()), Request::Status {}).unwrap())
        .await
        .unwrap();
    assert!(matches!(shard, RoomReply::Shard(status) if status.name == "Master"));
    assert_eq!(
        controller
            .invoke(Envelope::new(Target::Shard("Missing".into()), Request::Status {}).unwrap())
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    for (target, request) in [
        (Target::Room, Request::ReadConfiguration {}),
        (Target::Shard("Master".into()), Request::Presence {}),
        (Target::Room, Request::Save {}),
        (Target::Room, Request::Kill {}),
    ] {
        assert_eq!(
            controller
                .invoke(Envelope::new(target, request).unwrap())
                .await
                .unwrap_err()
                .code,
            ErrorCode::NotReady
        );
    }
    assert_eq!(
        controller
            .invoke(Envelope {
                target: Target::Shard(String::new()),
                request: Request::Status {},
                timeout: None
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::Invalid
    );
    fs::write(state, saved).unwrap();
    controller.room.shutdown_priority().await.unwrap();
    controller.room.close_telemetry().await.unwrap();
}

fn stopping_requests(notice: Option<model::Countdown>) -> [Request; 3] {
    [
        Request::Stop {
            notice: notice.clone(),
        },
        Request::Restart {
            notice: notice.clone(),
        },
        Request::UpdateMods {
            notice,
            restart: true,
        },
    ]
}

#[tokio::test]
async fn accepted_stop_requests_own_room_resources_before_child_admission() {
    for request in stopping_requests(None) {
        let (_directory, _cluster, controller) = running_controller().await;
        let restart = matches!(request, Request::Restart { .. });
        let mut invocation = Box::pin(controller.invoke(room_request(request)));
        assert!(futures::poll!(&mut invocation).is_pending());
        let mut competing = Box::pin(
            controller.room.invoke(
                Envelope::new(
                    Target::Shard("Master".into()),
                    Request::Evaluate {
                        source: "true".into(),
                    },
                )
                .unwrap(),
            ),
        );
        let std::task::Poll::Ready(Err(error)) = futures::poll!(&mut competing) else {
            panic!("a retained parent must already own Room mutation")
        };
        assert_eq!(error.code, ErrorCode::Busy);
        drop(competing);
        let response = tokio::time::timeout(Duration::from_secs(3), invocation)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            controller.room.status().phase,
            if restart {
                Phase::Running
            } else {
                Phase::Stopped
            }
        );
        assert_eq!(controller.mutation.available_permits(), 1);
        if restart {
            assert!(matches!(
                response,
                RoomReply::Restarted { restart: true, .. }
            ));
            controller.room.shutdown_priority().await.unwrap();
        }
        let stopped = tokio::time::timeout(Duration::from_secs(1), controller.room.while_stopped())
            .await
            .unwrap()
            .unwrap();
        drop(stopped);
        controller.room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn direct_room_kill_interrupts_a_stop_reserved_before_child_admission() {
    for request in stopping_requests(None) {
        let (_directory, _cluster, controller) = running_controller().await;
        let mut records = controller
            .room
            .local_log()
            .events
            .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
        let mut invocation = Box::pin(controller.invoke(room_request(request)));
        assert!(futures::poll!(&mut invocation).is_pending());
        let parent = controller
            .operations
            .lock()
            .unwrap()
            .current
            .clone()
            .unwrap();
        let mut killing = Box::pin(controller.room.invoke(room_request(Request::Kill {})));
        assert!(futures::poll!(&mut killing).is_pending());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), invocation)
                .await
                .unwrap()
                .unwrap_err()
                .code,
            ErrorCode::Unknown
        );
        tokio::time::timeout(Duration::from_secs(3), &mut killing)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(controller.mutation.available_permits(), 1);
        assert!(
            !records
                .drain()
                .iter()
                .any(|record| record["body"]["method"] == "stop"
                    && record["body"]["phase"] == "started"
                    && record["attributes"]["dst.operation.parent_id"] == parent.id),
            "a new watch subscription must not forget the Kill revision"
        );
        assert!(
            controller
                .room
                .driver_states()
                .values()
                .all(|state| !state.running)
        );
        controller.room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn rejected_stop_requests_do_not_publish_acceptance_or_clear_pending_start() {
    for scenario in [
        "controller_busy",
        "room_busy",
        "pending",
        "updating",
        "gate",
        "notice",
        "scope",
        "timeout",
    ] {
        let (_directory, _cluster, controller) = running_controller().await;
        let pending = OperationContext::new(Source::Rpc, Layer::Request, None);
        *controller.pending_start.lock().unwrap() = Some(pending.clone());
        let previous = controller.operations.lock().unwrap().clone();
        let mut records = controller
            .room
            .local_log()
            .events
            .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
        let permit = (scenario == "controller_busy")
            .then(|| controller.mutation.clone().try_acquire_owned().unwrap());
        let mut room_work = if scenario == "room_busy" {
            let mut call = Box::pin(
                controller.room.invoke(
                    Envelope::new(
                        Target::Shard("Master".into()),
                        Request::Evaluate {
                            source: "slow".into(),
                        },
                    )
                    .unwrap(),
                ),
            );
            assert!(futures::poll!(&mut call).is_pending());
            Some(call)
        } else {
            None
        };
        if scenario == "pending" || scenario == "updating" {
            controller
                .update_policy("test_pending", None, |_, state| {
                    state.queue_mod_update(true)?;
                    if scenario == "updating" {
                        state.mods.phase = ModPhase::Updating;
                        state.mods.attempts = 1;
                    }
                    Ok(())
                })
                .unwrap();
        } else if scenario == "gate" {
            controller
                .room
                .begin_service_shutdown(ShutdownDeadlines::new(Instant::now()));
        }
        let mut envelope = room_request(if scenario == "pending" || scenario == "updating" {
            Request::UpdateMods {
                notice: None,
                restart: true,
            }
        } else {
            Request::Stop { notice: None }
        });
        let expected = match scenario {
            "notice" => {
                envelope.request = Request::Stop {
                    notice: Some(model::Countdown {
                        template: "closing".into(),
                        delay: -1.0,
                        interval: 1.0,
                        parameters: Default::default(),
                    }),
                };
                ErrorCode::Invalid
            }
            "scope" => {
                envelope.target = Target::Shard("Master".into());
                envelope.request = Request::UpdateMods {
                    notice: None,
                    restart: true,
                };
                ErrorCode::Unsupported
            }
            "timeout" => {
                envelope.timeout = Some(0.0);
                ErrorCode::Invalid
            }
            "gate" => ErrorCode::NotReady,
            _ => ErrorCode::Busy,
        };
        let mut invocation = Box::pin(controller.invoke(envelope));
        let std::task::Poll::Ready(Err(error)) = futures::poll!(&mut invocation) else {
            panic!("{scenario} must fail before acceptance")
        };
        assert_eq!(error.code, expected, "{scenario}");
        drop(invocation);
        assert_eq!(*controller.operations.lock().unwrap(), previous);
        assert_eq!(
            controller
                .pending_start
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .id,
            pending.id
        );
        assert!(
            !records
                .drain()
                .iter()
                .any(
                    |record| record["attributes"]["dst.operation.layer"] == "request"
                        && record["body"]["phase"] == "accepted"
                )
        );
        drop(permit);
        if let Some(call) = room_work.as_mut() {
            call.await.unwrap();
        }
        drop(room_work);
        controller.room.shutdown_priority().await.unwrap();
        controller.room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn busy_controller_requests_preserve_an_existing_room_stop_notice() {
    let (_directory, cluster, controller) = running_controller().await;
    let hold = cluster.join("Master/hold-announce");
    fs::write(&hold, "").unwrap();
    let mut records = controller
        .room
        .local_log()
        .events
        .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
    let notice = model::Countdown {
        template: "original {remaining}".into(),
        delay: 0.15,
        interval: 30.0,
        parameters: Default::default(),
    };
    let mut stopping = Box::pin(controller.room.invoke(room_request(Request::Stop {
        notice: Some(notice),
    })));
    assert!(futures::poll!(&mut stopping).is_pending());
    wait_for(|| cluster.join("Master/announce-waiting").exists()).await;
    let original = controller.room.status().operations.current.unwrap();
    let previous = controller.operations.lock().unwrap().clone();
    let pending = OperationContext::new(Source::Rpc, Layer::Request, None);
    *controller.pending_start.lock().unwrap() = Some(pending.clone());
    for request in stopping_requests(None) {
        let mut invocation = Box::pin(controller.invoke(room_request(request)));
        let std::task::Poll::Ready(Err(error)) = futures::poll!(&mut invocation) else {
            panic!("a running Room stop must reject the Controller before acceptance")
        };
        assert_eq!(error.code, ErrorCode::Busy);
        assert_eq!(*controller.operations.lock().unwrap(), previous);
        assert_eq!(
            controller.room.status().operations.current.as_ref(),
            Some(&original)
        );
        assert_eq!(
            controller
                .pending_start
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .id,
            pending.id
        );
    }
    assert_eq!(
        controller.policy_state().unwrap().mods.phase,
        ModPhase::Idle
    );
    fs::remove_file(hold).unwrap();
    tokio::time::timeout(Duration::from_secs(2), &mut stopping)
        .await
        .unwrap()
        .unwrap();
    let completed = controller.room.status().operations.last.unwrap();
    assert_eq!(completed.id, original.id);
    assert_eq!(completed.error, None);
    let announcements = fs::read_to_string(cluster.join("announcements")).unwrap();
    assert_eq!(announcements.lines().count(), 2);
    for line in announcements.lines() {
        let announcement: Value = serde_json::from_str(line).unwrap();
        assert!(
            announcement["message"]
                .as_str()
                .unwrap()
                .starts_with("original ")
        );
    }
    let records = records.drain();
    assert!(!records.iter().any(
        |record| record["attributes"]["dst.operation.layer"] == "request"
            && record["body"]["phase"] == "accepted"
    ));
    for stage in ["first", "final"] {
        assert_eq!(
            records
                .iter()
                .filter(
                    |record| record["event_name"] == "dst.server.shutdown_notice"
                        && record["attributes"]["dst.operation.id"] == original.id
                        && record["body"]["stage"] == stage
                        && record["body"]["outcome"] == "accepted"
                )
                .count(),
            1
        );
    }
    assert_eq!(controller.mutation.available_permits(), 1);
    drop(controller.room.while_stopped().await.unwrap());
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn room_request_limit_rejects_stop_and_kill_before_controller_acceptance() {
    let (_directory, cluster, controller) = running_controller().await;
    fs::write(cluster.join("Master/hold-presence"), "").unwrap();
    let mut held = Vec::new();
    let presence = Envelope::new(Target::Shard("Master".into()), Request::Presence {}).unwrap();
    for _ in 0..=64 {
        let mut query = Box::pin(controller.room.invoke(presence.clone()));
        match futures::poll!(&mut query) {
            std::task::Poll::Pending => held.push(query),
            std::task::Poll::Ready(Err(error)) if error.code == ErrorCode::Busy => break,
            result => panic!("unexpected held query result: {result:?}"),
        }
    }
    assert_eq!(held.len(), 64);
    let previous = controller.operations.lock().unwrap().clone();
    for request in stopping_requests(None) {
        let mut invocation = Box::pin(controller.invoke(room_request(request)));
        let std::task::Poll::Ready(Err(error)) = futures::poll!(&mut invocation) else {
            panic!("the parent must reserve a Room request slot before acceptance")
        };
        assert_eq!(error.code, ErrorCode::Busy);
        assert_eq!(*controller.operations.lock().unwrap(), previous);
    }
    let mut start = Box::pin(controller.invoke(room_request(Request::Start {})));
    assert!(futures::poll!(&mut start).is_pending());
    let kill = room_request(Request::Kill {});
    let mut rejected = Box::pin(controller.invoke(kill.clone()));
    let std::task::Poll::Ready(Err(error)) = futures::poll!(&mut rejected) else {
        panic!("a full room must reject Kill before interrupting the accepted Start")
    };
    assert_eq!(error.code, ErrorCode::Busy);
    assert!(
        matches!(start.await.unwrap(), RoomReply::Game(status) if status.room.phase == Phase::Running)
    );
    assert!(!controller.room.requires_container_restart());
    held.pop();
    let mut accepted = Box::pin(controller.invoke(kill));
    assert!(futures::poll!(&mut accepted).is_pending());
    let mut query = Box::pin(controller.room.invoke(presence));
    let std::task::Poll::Ready(Err(error)) = futures::poll!(&mut query) else {
        panic!("accepted Kill must own the last room request slot")
    };
    assert_eq!(error.code, ErrorCode::Busy);
    let stopped = accepted.await.and_then(RoomReply::into_stopped).unwrap();
    assert!(stopped.force_requested);
    drop(held);
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn dropping_the_caller_keeps_the_accepted_stop_owned_through_handoff() {
    let (_directory, _cluster, controller) = running_controller().await;
    let mut invocation = Box::pin(controller.invoke(room_request(Request::Stop { notice: None })));
    assert!(futures::poll!(&mut invocation).is_pending());
    let parent = controller
        .operations
        .lock()
        .unwrap()
        .current
        .clone()
        .unwrap();
    drop(invocation);
    let mut competing = Box::pin(
        controller.room.invoke(
            Envelope::new(
                Target::Shard("Master".into()),
                Request::Evaluate {
                    source: "true".into(),
                },
            )
            .unwrap(),
        ),
    );
    let std::task::Poll::Ready(Err(error)) = futures::poll!(&mut competing) else {
        panic!("caller cancellation must not release the retained reservation")
    };
    assert_eq!(error.code, ErrorCode::Busy);
    drop(competing);
    wait_for(|| {
        controller.mutation.available_permits() == 1
            && controller
                .operations
                .lock()
                .unwrap()
                .last
                .as_ref()
                .is_some_and(|operation| operation.id == parent.id)
    })
    .await;
    assert_eq!(controller.room.status().phase, Phase::Stopped);
    assert_eq!(
        controller
            .operations
            .lock()
            .unwrap()
            .last
            .as_ref()
            .unwrap()
            .error,
        None
    );
    drop(controller.room.while_stopped().await.unwrap());
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn failure_before_stop_handoff_releases_resources_and_discards_only_its_intent() {
    for queue_failure in [true, false] {
        let (_directory, cluster, controller) = running_controller().await;
        let blocked = cluster.join(".dst-config-write.tmp");
        if queue_failure {
            fs::create_dir(&blocked).unwrap();
        }
        let request = if queue_failure {
            Request::UpdateMods {
                notice: None,
                restart: true,
            }
        } else {
            Request::Stop { notice: None }
        };
        let mut invocation = Box::pin(controller.invoke(room_request(request)));
        assert!(futures::poll!(&mut invocation).is_pending());
        if !queue_failure {
            controller
                .interrupted
                .send_modify(|revision| *revision += 1);
        }
        let error = tokio::time::timeout(Duration::from_secs(2), invocation)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(
            error.code,
            if queue_failure {
                ErrorCode::Internal
            } else {
                ErrorCode::Unknown
            }
        );
        if queue_failure {
            fs::remove_dir(blocked).unwrap();
        }
        assert_eq!(controller.mutation.available_permits(), 1);
        assert_eq!(
            controller.policy_state().unwrap().mods.phase,
            ModPhase::Idle
        );
        assert_eq!(controller.room.status().phase, Phase::Running);
        controller.closing.store(true, Ordering::Release);
        let mut deadlines = ShutdownDeadlines::new(Instant::now());
        deadlines.notice = Instant::now() + model::NOTICE_SEND_TIMEOUT + Duration::from_millis(80);
        controller.room.begin_service_shutdown(deadlines);
        let context = OperationContext::new(Source::Signal, Layer::Policy, None);
        tokio::time::timeout(
            Duration::from_secs(2),
            controller.shutdown_game(Some(deadlines), &context),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            fs::read_to_string(cluster.join("announcements"))
                .unwrap()
                .lines()
                .count(),
            2,
            "the failed parent's None must not suppress a later service notice"
        );
        controller.room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn cancelling_parent_wait_after_handoff_preserves_child_ownership_and_notice() {
    let (_directory, cluster, controller) = running_controller().await;
    let hold = cluster.join("Master/hold-announce");
    fs::write(&hold, "").unwrap();
    let notice = model::Countdown {
        template: "existing {remaining}".into(),
        delay: 0.15,
        interval: 30.0,
        parameters: Default::default(),
    };
    let mut invocation = Box::pin(controller.invoke(room_request(Request::Stop {
        notice: Some(notice),
    })));
    assert!(futures::poll!(&mut invocation).is_pending());
    let parent = controller
        .operations
        .lock()
        .unwrap()
        .current
        .clone()
        .unwrap();
    wait_for(|| cluster.join("Master/announce-waiting").exists()).await;
    let child = controller.room.status().operations.current.unwrap();
    assert_ne!(child.id, parent.id);
    controller
        .interrupted
        .send_modify(|revision| *revision += 1);
    assert_eq!(invocation.await.unwrap_err().code, ErrorCode::Unknown);
    let mut competing = Box::pin(
        controller.room.invoke(
            Envelope::new(
                Target::Shard("Master".into()),
                Request::Evaluate {
                    source: "true".into(),
                },
            )
            .unwrap(),
        ),
    );
    let std::task::Poll::Ready(Err(error)) = futures::poll!(&mut competing) else {
        panic!("the child must retain its own Room permit")
    };
    assert_eq!(error.code, ErrorCode::Busy);
    drop(competing);
    controller.closing.store(true, Ordering::Release);
    let deadlines = ShutdownDeadlines::new(Instant::now());
    controller.room.begin_service_shutdown(deadlines);
    fs::remove_file(hold).unwrap();
    let context = OperationContext::new(Source::Signal, Layer::Policy, None);
    tokio::time::timeout(
        Duration::from_secs(2),
        controller.shutdown_game(Some(deadlines), &context),
    )
    .await
    .unwrap()
    .unwrap();
    let completed = controller.room.status().operations.last.unwrap();
    assert_eq!(completed.id, child.id);
    assert_eq!(completed.error, None);
    assert_eq!(
        controller
            .operations
            .lock()
            .unwrap()
            .last
            .as_ref()
            .unwrap()
            .error,
        Some(ErrorCode::Unknown)
    );
    let announcements = fs::read_to_string(cluster.join("announcements")).unwrap();
    assert_eq!(announcements.lines().count(), 2);
    for line in announcements.lines() {
        let announcement: Value = serde_json::from_str(line).unwrap();
        assert!(
            announcement["message"]
                .as_str()
                .unwrap()
                .starts_with("existing ")
        );
    }
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn controller_and_room_share_handoff_and_reap_a_cancelled_updater() {
    let (_directory, cluster, controller) = running_controller().await;
    fs::write(
        cluster.join("mods/dedicated_server_mods_setup.lua"),
        "ServerModSetup(1)\n",
    )
    .unwrap();
    fs::write(cluster.join("mods/hold-download"), "").unwrap();
    let room = controller.room.clone();
    let updating = tokio::spawn(async move {
        room.invoke(room_request(Request::UpdateMods {
            notice: None,
            restart: true,
        }))
        .await
    });
    let pid_path = cluster.join("mods/download-pid");
    wait_for(|| pid_path.exists()).await;
    let pid: i32 = fs::read_to_string(pid_path).unwrap().parse().unwrap();
    updating.abort();
    assert!(updating.await.unwrap_err().is_cancelled());
    let permit = controller.mutation.clone().acquire_owned().await.unwrap();
    // Check the handoff deadline independently of how long the OS takes to reap the updater.
    tokio::time::pause();
    let start = Instant::now();
    let mut deadlines = ShutdownDeadlines::new(start);
    deadlines.handoff = start + Duration::from_millis(220);
    controller.closing.store(true, Ordering::Release);
    controller.room.begin_service_shutdown(deadlines);
    let mut records = controller
        .room
        .local_log()
        .events
        .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
    let context = OperationContext::new(Source::Signal, Layer::Policy, None);
    let mut shutting = Box::pin(controller.shutdown_game(Some(deadlines), &context));
    assert!(futures::poll!(&mut shutting).is_pending());
    tokio::time::advance(Duration::from_millis(140)).await;
    drop(permit);
    assert!(futures::poll!(&mut shutting).is_pending());
    let mut handoff_timed_out = || {
        records
            .drain()
            .iter()
            .any(|record| record["body"]["reason"] == "handoff_timeout")
    };
    tokio::time::sleep_until(deadlines.handoff - Duration::from_millis(2)).await;
    assert!(futures::poll!(&mut shutting).is_pending());
    assert!(!handoff_timed_out());
    tokio::time::sleep_until(deadlines.handoff).await;
    assert!(futures::poll!(&mut shutting).is_pending());
    assert!(handoff_timed_out());
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(3), shutting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    let last = controller.room.status().operations.last.unwrap();
    assert_eq!(last.error, Some(ErrorCode::Unknown));
    assert!(!controller.room.requires_container_restart());
    for name in ["Master", "Caves"] {
        assert_eq!(
            fs::read_to_string(cluster.join(name).join("native-lifecycle")).unwrap(),
            "start\nshutdown\nshutdown_save\n"
        );
    }
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn undrained_mods_updater_requires_a_new_container_even_if_the_caller_stops_waiting() {
    for cancel in [false, true] {
        let (_directory, cluster, controller) = running_controller().await;
        let room = &controller.room;
        controller.stop(None, None, None).await.unwrap();
        loaded_mod_fixture(&cluster);
        let hold = cluster.join("mods/hold-download");
        fs::write(&hold, "").unwrap();
        controller.initialize().unwrap();
        controller.tick().await.unwrap();
        let pid_path = cluster.join("mods/download-pid");
        wait_for(|| pid_path.exists()).await;
        let pid = fs::read_to_string(pid_path).unwrap();
        // Keep stdout open past the drain deadline without leaving a descendant running.
        let pipe = fs::File::options()
            .write(true)
            .open(format!("/proc/{pid}/fd/1"))
            .unwrap();
        if cancel {
            controller.bump_interrupted();
            wait_for(|| controller.mutation.available_permits() == 1).await;
        }
        fs::remove_file(hold).unwrap();
        let process = PathBuf::from("/proc").join(pid);
        wait_for(|| !process.exists()).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs_f64(model::OUTPUT_DRAIN_TIMEOUT + 1.0)).await;
        tokio::time::resume();
        wait_for(|| {
            room.status().operations.current.is_none()
                && controller.mutation.available_permits() == 1
        })
        .await;
        drop(pipe);

        assert!(room.requires_container_restart());
        assert_eq!(room.status().phase, Phase::Failed);
        assert!(room.status().error.unwrap().cleanup_failed());
        controller.record_stop().unwrap();
        let mods = controller.policy_state().unwrap().mods;
        assert_eq!(mods.phase, ModPhase::Updating);
        assert_eq!(mods.attempts, 1);
        let invoke = |request| room.invoke(room_request(request));
        for request in [
            Request::Start {},
            Request::UpdateMods {
                restart: false,
                notice: None,
            },
        ] {
            assert_eq!(invoke(request).await.unwrap_err().code, ErrorCode::NotReady);
        }
        let error = preloader::catalog(room.clone(), Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotReady);
        invoke(Request::SetAdmin {
            userid: "KU_test".into(),
            enabled: true,
        })
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(cluster.join("adminlist.txt")).unwrap(),
            "KU_test\n"
        );
        controller.initialize().unwrap();
        let resumed = controller.policy_state().unwrap().mods;
        assert!(matches!(resumed.phase, ModPhase::Retry { .. }));
        assert_eq!(resumed.attempts, 1);
        room.close_telemetry().await.unwrap();
    }
}

async fn running_controller() -> (tempfile::TempDir, PathBuf, Arc<Controller>) {
    running_controller_with(Default::default()).await
}

async fn running_controller_with(
    telemetry: crate::telemetry::TelemetryConfig,
) -> (tempfile::TempDir, PathBuf, Arc<Controller>) {
    let directory = tempfile::tempdir().unwrap();
    let cluster = directory.path().join("cluster");
    fs::create_dir(&cluster).unwrap();
    fs::write(cluster.join("cluster.ini"), "[SHARD]\nshard_enabled=true\ncluster_key=closing-fixture\nmaster_port=19000\nmaster_ip=127.0.0.1\n").unwrap();
    for (name, id, port) in [("Master", 1, 19100), ("Caves", 2, 19200)] {
        fs::create_dir(cluster.join(name)).unwrap();
        fs::write(cluster.join(name).join("server.ini"), format!("[NETWORK]\nserver_port={port}\n[SHARD]\nis_master={}\nid={id}\nname={name}\n[STEAM]\nmaster_server_port={}\n", id == 1, port + 1)).unwrap();
    }
    let executable = directory.path().join("install/bin64/game.py");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::create_dir(cluster.join("mods")).unwrap();
    std::os::unix::fs::symlink(cluster.join("mods"), directory.path().join("install/mods"))
        .unwrap();
    let downloader = r#"#!/usr/bin/env python3
import os, pathlib, sys, time
if '-only_update_server_mods' in sys.argv:
    mods = pathlib.Path(__file__).resolve().parents[1] / 'mods'
    (mods / 'download-pid.tmp').write_text(str(os.getpid()))
    (mods / 'download-pid.tmp').replace(mods / 'download-pid')
    while (mods / 'hold-download').exists(): time.sleep(0.005)
    with (mods / 'downloads').open('a') as output:
        output.write('download\n')
    print('FinishDownloadingServerMods Complete! Process trying to quit nicely..', flush=True)
    raise SystemExit(0)
"#;
    write_executable(&executable, format!("{downloader}{GAME_FIXTURE}"));
    let room = Room::open(
        &cluster,
        executable,
        DriverOptions::default(),
        EventHub::default(),
        telemetry,
    )
    .unwrap();
    let controller = test_controller(room);
    controller.start(None).await.unwrap();
    (directory, cluster, controller)
}

fn test_controller(room: Arc<Room>) -> Arc<Controller> {
    Controller::new(room)
}

fn loaded_mod_fixture(cluster: &std::path::Path) -> Vec<u8> {
    fs::write(
        cluster.join("mods/dedicated_server_mods_setup.lua"),
        "ServerModSetup('2189004162')\n",
    )
    .unwrap();
    for name in ["Master", "Caves"] {
        fs::write(
            cluster.join(name).join("enabled-mods.json"),
            r#"[{"id":"workshop-2189004162","version":"1"},{"id":"local-mod","version":"local"}]"#,
        )
        .unwrap();
    }
    let fixture: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/steam/published_file_details.json"
    ))
    .unwrap();
    let mut item = fixture["response"]["publishedfiledetails"][0].clone();
    item["hcontent_file"] = json!("1");
    item["tags"] = json!([{"tag":"version:2"}]);
    serde_json::to_vec(
        &json!({"response":{"result":1,"resultcount":1,"publishedfiledetails":[item]}}),
    )
    .unwrap()
}

#[tokio::test]
async fn equal_declared_versions_ignore_content_metadata_changes() {
    use crate::steam::tests::{Server, response};
    let (_directory, cluster, controller) = running_controller().await;
    let mut body: Value = serde_json::from_slice(&loaded_mod_fixture(&cluster)).unwrap();
    body["response"]["publishedfiledetails"][0]["tags"] = json!([{"tag":"version:1.0.50"}]);
    for shard in ["Master", "Caves"] {
        fs::write(
            cluster.join(shard).join("enabled-mods.json"),
            r#"[{"id":"workshop-2189004162","version":"1.0.50"}]"#,
        )
        .unwrap();
    }
    let server = Server::start(vec![response(200, "", &serde_json::to_vec(&body).unwrap())]).await;
    controller.check_mods(&Ok(server.client())).await;
    let outdated = controller.mod_check.lock().unwrap().targets.clone();
    controller.room.shutdown_priority().await.unwrap();
    assert!(
        outdated.is_empty(),
        "equal game versions must not restart the room"
    );
}

#[tokio::test]
async fn workshop_checks_feed_maintenance_and_report_network_failures_without_stopping_games() {
    use crate::steam::tests::{Server, response};
    let (_directory, cluster, controller) = running_controller().await;
    controller
        .check_mods(&Err(crate::steam::Error::Timeout))
        .await;
    {
        let report = controller.mod_check.lock().unwrap();
        assert!(report.checked_at.is_some());
        assert!(report.error.is_none());
        assert!(report.versions.is_empty());
    }
    let queries =
        |shard: &str| fs::read_to_string(cluster.join(shard).join("mod-queries")).unwrap();
    for shard in ["Master", "Caves"] {
        assert_eq!(queries(shard), "mods\n");
    }
    let body = loaded_mod_fixture(&cluster);
    let server = Server::start(vec![response(200, "", &body)]).await;
    controller.check_mods(&Ok(server.client())).await;
    for shard in ["Master", "Caves"] {
        assert_eq!(queries(shard), "mods\nmods\nmods\n");
    }
    assert_eq!(
        server.count(),
        1,
        "the same Mod on two shards is queried once"
    );
    assert_eq!(
        controller
            .mod_check
            .lock()
            .unwrap()
            .targets
            .keys()
            .copied()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([2189004162])
    );
    let inputs = controller.inputs(&controller.room.status()).await;
    let mut state = controller.policy_state().unwrap();
    let plan = controller
        .policy()
        .unwrap()
        .plan(&mut state, Utc::now(), &inputs)
        .unwrap();
    assert!(matches!(plan.action, Some(Action::Announce { .. })));
    let failed = Server::start(vec![response(403, "", b"private upstream text")]).await;
    controller.check_mods(&Ok(failed.client())).await;
    assert!(controller.mod_check.lock().unwrap().targets.is_empty());
    let check = controller.status().unwrap().agent.mod_check;
    assert!(check.error.unwrap().contains("403"));
    assert_eq!(controller.room.status().phase, Phase::Running);
    assert_eq!(*controller.exit.borrow(), None);
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn workshop_network_waits_do_not_hold_room_mutation_ownership() {
    let (_directory, cluster, controller) = running_controller().await;
    loaded_mod_fixture(&cluster);
    let server = crate::steam::tests::Server::start(vec![Vec::new()]).await;
    let checking = controller.clone();
    let client = Ok(server.client());
    let task = tokio::spawn(async move { checking.check_mods(&client).await });
    wait_for(|| server.count() == 1).await;
    tokio::time::timeout(Duration::from_secs(5), controller.stop(None, None, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(controller.room.status().phase, Phase::Stopped);
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn policy_or_target_changes_discard_pending_workshop_observations() {
    use crate::steam::tests::{Server, response};
    for verifying in [false, true] {
        let (_directory, cluster, controller) = running_controller().await;
        let body = loaded_mod_fixture(&cluster);
        if verifying {
            seed_verification(&controller, 1);
        }
        let hold = cluster.join("Master/hold-mods");
        fs::write(&hold, "").unwrap();
        let server = Server::start(vec![response(200, "", &body)]).await;
        let checking = controller.clone();
        let client = Ok(server.client());
        let task = tokio::spawn(async move { checking.check_mods(&client).await });
        wait_for(|| cluster.join("Master/mods-waiting").exists()).await;
        if verifying {
            controller
                .update_policy("test_targets", None, |_, state| {
                    state.mods.targets = target("3");
                    Ok(())
                })
                .unwrap();
        } else {
            controller
                .room
                .with_lock(|lock| {
                    Policy {
                        mod_auto_update: false,
                        ..Default::default()
                    }
                    .save(lock)
                })
                .unwrap();
        }
        let expected = controller.policy_state().unwrap().mods;
        fs::remove_file(hold).unwrap();
        task.await.unwrap();
        assert!(controller.mod_check.lock().unwrap().checked_at.is_none());
        assert_eq!(controller.policy_state().unwrap().mods, expected);
        controller.room.shutdown_priority().await.unwrap();
    }
}

fn target(version: &str) -> crate::mods::UpdateTargets {
    [(
        2189004162,
        crate::mods::UpdateTarget {
            version: version.into(),
            shards: ["Master".into(), "Caves".into()].into(),
        },
    )]
    .into()
}

fn seed_verification(controller: &Controller, attempts: u8) {
    controller
        .update_policy("test_targets", None, |_, state| {
            state.mods.enter_pending();
            state.mods.phase = ModPhase::Verifying;
            state.mods.attempts = attempts;
            state.mods.targets = target("2");
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn unchanged_downloads_exhaust_one_persistent_budget_without_stopping_on_uncertainty() {
    use crate::steam::tests::{Server, response};
    let (_directory, cluster, controller) = running_controller().await;
    let body = loaded_mod_fixture(&cluster);
    let server = Server::start(vec![response(200, "", &body); 4]).await;
    let client = Ok(server.client());
    controller.check_mods(&client).await;
    let targets = controller.mod_check.lock().unwrap().targets.clone();
    controller
        .room
        .with_lock(|lock| {
            let mut state = PolicyState::load(lock)?;
            state.mods.enter_pending();
            state.mods.targets = targets;
            state.save(lock)
        })
        .unwrap();
    for attempt in 1..=3 {
        controller.stop(None, None, None).await.unwrap();
        let action = controller
            .room
            .with_lock(|lock| {
                let mut state = PolicyState::load(lock)?;
                let plan = Policy::load(lock)?.plan(
                    &mut state,
                    Utc::now() + chrono::TimeDelta::seconds(301),
                    &Inputs::default(),
                )?;
                state.save(lock)?;
                Ok(plan.action.unwrap())
            })
            .unwrap();
        assert_eq!(action, Action::UpdateMods { attempt });
        controller
            .action(action, controller.interrupted.subscribe())
            .await
            .unwrap();
        assert_eq!(
            controller.policy_state().unwrap().mods.phase,
            ModPhase::Verifying
        );
        controller.initialize().unwrap();
        assert_eq!(controller.policy_state().unwrap().mods.attempts, attempt);
        controller.start(None).await.unwrap();
        controller
            .check_mods(&Err(crate::steam::Error::Transport(
                crate::steam::TransportError::Connection,
            )))
            .await;
        assert_eq!(
            controller.policy_state().unwrap().mods.phase,
            ModPhase::Verifying
        );
        assert_eq!(controller.room.status().phase, Phase::Running);
        assert_eq!(controller.policy_state().unwrap().mods.attempts, attempt);
        controller.check_mods(&client).await;
        assert_eq!(controller.policy_state().unwrap().mods.attempts, attempt);
    }
    assert_eq!(
        controller.policy_state().unwrap().mods.phase,
        ModPhase::Failed
    );
    assert_eq!(
        fs::read_to_string(cluster.join("mods/downloads")).unwrap(),
        "download\ndownload\ndownload\n"
    );
    controller.tick().await.unwrap();
    wait_for(|| {
        controller.room.status().phase == Phase::Stopped
            && controller.mutation.available_permits() == 1
    })
    .await;
    let pids: Vec<_> = controller
        .room
        .driver_states()
        .into_values()
        .map(|shard| shard.pid)
        .collect();
    let rejected = controller
        .invoke(room_request(Request::Restart { notice: None }))
        .await
        .unwrap_err();
    assert_eq!(rejected.code, ErrorCode::NotReady);
    assert_eq!(
        controller
            .room
            .driver_states()
            .into_values()
            .map(|shard| shard.pid)
            .collect::<Vec<_>>(),
        pids
    );
    let queued = controller
        .invoke(room_request(Request::UpdateMods {
            restart: true,
            notice: None,
        }))
        .await
        .unwrap();
    assert!(matches!(
        queued,
        RoomReply::Queued {
            queued: true,
            restart: true
        }
    ));
    assert_eq!(controller.policy_state().unwrap().mods.attempts, 0);
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn verification_keeps_missing_participants_and_finishes_locally_without_steam() {
    use crate::steam::tests::{Server, response};
    let (_directory, cluster, controller) = running_controller().await;
    let body = loaded_mod_fixture(&cluster);
    seed_verification(&controller, 2);
    fs::write(
        cluster.join("Master/enabled-mods.json"),
        r#"[{"id":"workshop-2189004162","version":"2"}]"#,
    )
    .unwrap();
    fs::write(cluster.join("Caves/enabled-mods.json"), "[]").unwrap();
    let server = Server::start(vec![response(200, "", &body)]).await;
    controller.check_mods(&Ok(server.client())).await;
    let state = controller.policy_state().unwrap();
    assert_eq!(state.mods.phase, ModPhase::Verifying);
    assert_eq!(state.mods.targets, target("2"));
    assert_eq!(state.mods.attempts, 2);
    assert!(state.mods.error.is_some());
    controller.initialize().unwrap();
    assert_eq!(controller.policy_state().unwrap().mods.targets, target("2"));
    fs::write(
        cluster.join("Caves/enabled-mods.json"),
        r#"[{"id":"workshop-2189004162","version":"2"}]"#,
    )
    .unwrap();
    controller
        .check_mods(&Err(crate::steam::Error::Transport(
            crate::steam::TransportError::Connection,
        )))
        .await;
    assert_eq!(controller.policy_state().unwrap().mods, Default::default());
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn a_fresh_closed_agent_can_download_without_repeating_forbidden_starts() {
    let (directory, cluster, previous) = running_controller().await;
    loaded_mod_fixture(&cluster);
    previous.stop(None, None, None).await.unwrap();
    seed_verification(&previous, 2);
    previous
        .room
        .with_lock(|lock| {
            one_hour_window(180).save(lock)?;
            lock.update_state(|doc| {
                doc.insert("recovery".into(), json!({"used":true}));
                Ok(())
            })?;
            Ok(())
        })
        .unwrap();
    previous.room.close_telemetry().await.unwrap();
    drop(previous);
    wait_for(|| crate::files::RoomLock::try_acquire(&cluster).is_ok()).await;
    let room = Room::open(
        &cluster,
        directory.path().join("install/bin64/game.py"),
        DriverOptions::default(),
        EventHub::default(),
        Default::default(),
    )
    .unwrap();
    let controller = test_controller(room);
    assert!(!controller.room.requires_container_restart());
    assert!(controller.room.driver_states().is_empty());
    controller.initialize().unwrap();
    controller
        .invoke(room_request(Request::UpdateMods {
            restart: true,
            notice: None,
        }))
        .await
        .unwrap();
    controller.tick().await.unwrap();
    wait_for(|| {
        controller.mutation.available_permits() == 1
            && controller.policy_state().unwrap().mods.phase == ModPhase::Verifying
    })
    .await;
    let maintenance = controller.policy_state().unwrap().mods;
    assert!(maintenance.manual);
    assert_eq!(maintenance.attempts, 1);
    assert_eq!(maintenance.targets, target("2"));
    assert_eq!(
        fs::read_to_string(cluster.join("mods/downloads")).unwrap(),
        "download\n"
    );
    let mut events = controller
        .room
        .local_log()
        .events
        .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
    let control = cluster.join(crate::files::STATE_FILE);
    let saved = fs::File::open(&control).unwrap();
    for _ in 0..3 {
        controller.tick().await.unwrap();
        wait_for(|| controller.mutation.available_permits() == 1).await;
        assert!(
            !events
                .drain()
                .iter()
                .any(|record| record["event_name"] == "dst.server.operation"
                    && record["body"]["method"] == "start")
        );
        assert_eq!(controller.policy_state().unwrap().mods, maintenance);
        assert_eq!(
            fs::metadata(&control).unwrap().ino(),
            saved.metadata().unwrap().ino()
        );
    }
    assert!(matches!(
        controller.recovery().unwrap(),
        recovery::RecoveryState::Used { .. }
    ));
    controller
        .room
        .with_lock(|lock| one_hour_window(-30).save(lock))
        .unwrap();
    controller
        .invoke(room_request(Request::Start {}))
        .await
        .unwrap();
    controller.tick().await.unwrap();
    wait_for(|| {
        controller.mutation.available_permits() == 1
            && controller.room.status().phase == Phase::Running
    })
    .await;
    assert!(matches!(
        controller.recovery().unwrap(),
        recovery::RecoveryState::Used { .. }
    ));
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn partial_verification_preserves_all_targets_across_downloads_and_publications() {
    use crate::steam::tests::{Server, response};
    for first_version in ["2", "3"] {
        let (_directory, cluster, controller) = running_controller().await;
        let first = 2189004162;
        let second = first + 1;
        let mut body: Value = serde_json::from_slice(&loaded_mod_fixture(&cluster)).unwrap();
        body["response"]["publishedfiledetails"][0]["tags"] =
            json!([{"tag":format!("version:{first_version}")}]);
        let mut other = body["response"]["publishedfiledetails"][0].clone();
        other["publishedfileid"] = json!(second.to_string());
        other["tags"] = json!([{"tag":"version:2"}]);
        body["response"]["publishedfiledetails"]
            .as_array_mut()
            .unwrap()
            .push(other);
        body["response"]["resultcount"] = json!(2);
        let server = Server::start(vec![
            response(200, "", &serde_json::to_vec(&body).unwrap());
            2
        ])
        .await;
        let client = Ok(server.client());
        controller
            .update_policy("test_targets", None, |_, state| {
                state.mods.targets = target("2");
                state
                    .mods
                    .targets
                    .insert(second, state.mods.targets[&first].clone());
                state.queue_mod_update(true)
            })
            .unwrap();
        let origin = controller.policy_state().unwrap().mods.origin;
        for attempt in 1..=2 {
            controller.stop(None, None, None).await.unwrap();
            let action = controller
                .update_policy("test_plan", None, |lock, state| {
                    Ok(Policy::load(lock)?
                        .plan(
                            state,
                            Utc::now() + chrono::TimeDelta::seconds(301),
                            &Inputs::default(),
                        )?
                        .action)
                })
                .unwrap()
                .unwrap();
            assert_eq!(action, Action::UpdateMods { attempt });
            controller
                .action(action, controller.interrupted.subscribe())
                .await
                .unwrap();
            for shard in ["Master", "Caves"] {
                let mut loaded = vec![
                    json!({"id":format!("workshop-{second}"),"version":if attempt == 1 {"1"} else {"2"}}),
                ];
                if attempt == 1 || shard == "Master" {
                    loaded.push(json!({"id":format!("workshop-{first}"),"version":first_version}));
                }
                write_marker(
                    &cluster.join(shard).join("enabled-mods.json"),
                    &serde_json::to_string(&loaded).unwrap(),
                );
            }
            controller.start(None).await.unwrap();
            controller.check_mods(&client).await;
            let persisted = controller.policy_state().unwrap().mods;
            assert_eq!(persisted.attempts, attempt);
            assert_eq!(persisted.origin, origin);
            assert!(persisted.manual);
            assert_eq!(persisted.targets.len(), 2);
            assert_eq!(persisted.targets[&first].version, first_version);
            assert_eq!(
                persisted.targets[&first].shards,
                ["Master".into(), "Caves".into()].into()
            );
            if attempt == 1 {
                assert!(matches!(persisted.phase, ModPhase::Retry { .. }));
            } else {
                assert_eq!(persisted.phase, ModPhase::Verifying);
                assert!(persisted.error.is_some());
                controller.tick().await.unwrap();
                assert_eq!(controller.room.status().phase, Phase::Running);
            }
            controller.initialize().unwrap();
            assert_eq!(controller.policy_state().unwrap().mods, persisted);
        }
        write_marker(
            &cluster.join("Caves/enabled-mods.json"),
            &json!([
                {"id":format!("workshop-{first}"),"version":first_version},
                {"id":format!("workshop-{second}"),"version":"2"}
            ])
            .to_string(),
        );
        controller
            .check_mods(&Err(crate::steam::Error::Transport(
                crate::steam::TransportError::Connection,
            )))
            .await;
        assert_eq!(controller.policy_state().unwrap().mods, Default::default());
        assert_eq!(
            fs::read_to_string(cluster.join("mods/downloads")).unwrap(),
            "download\ndownload\n"
        );
        assert_eq!(server.count(), 2);
        controller.room.shutdown_priority().await.unwrap();
    }
}

#[tokio::test]
async fn direct_room_configuration_cancels_targets_and_partial_agent_errors_clear_observations() {
    for partial in [false, true] {
        let (_directory, cluster, controller) = running_controller().await;
        loaded_mod_fixture(&cluster);
        controller.stop(None, None, None).await.unwrap();
        for shard in ["Master", "Caves"] {
            write_marker(
                &cluster.join(shard).join("modoverrides.lua"),
                "return {['workshop-2189004162']={enabled=true}}\n",
            );
        }
        seed_verification(&controller, 1);
        let mut configuration = controller
            .room
            .with_lock(|lock| Ok(ClusterConfig::load(lock)?.into_value()))
            .unwrap();
        configuration["shards"]["Caves"]["mods"] = json!({});
        configuration["shards"]["Master"]["mods"] = json!({});
        let request = configure_request(&configuration);
        if partial {
            controller.mod_check.lock().unwrap().targets = target("2");
            *controller.pending_start.lock().unwrap() =
                Some(OperationContext::new(Source::Rpc, Layer::Policy, None));
            let mut events = controller
                .room
                .local_log()
                .events
                .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
            fs::create_dir(cluster.join("Master/.dst-config-write.tmp")).unwrap();
            let error = controller.invoke(request).await.unwrap_err();
            assert!(error.to_string().contains("Master/modoverrides.lua"));
            assert!(controller.pending_start.lock().unwrap().is_none());
            assert!(controller.mod_check.lock().unwrap().targets.is_empty());
            assert_eq!(
                controller.policy_state().unwrap().mods.targets[&2189004162].shards,
                ["Master".into()].into()
            );
            let records = events.drain();
            let accepted = records
                .iter()
                .find(|r| {
                    r["event_name"] == "dst.server.operation"
                        && r["body"]["method"] == "configure"
                        && r["body"]["phase"] == "accepted"
                })
                .unwrap();
            assert!(
                records
                    .iter()
                    .any(|r| r["body"]["reason"] == "configuration_changed"
                        && r["attributes"]["dst.operation.id"]
                            == accepted["attributes"]["dst.operation.id"])
            );
            fs::remove_dir(cluster.join("Master/.dst-config-write.tmp")).unwrap();
        } else {
            controller.room.invoke(request).await.unwrap();
            assert_eq!(controller.policy_state().unwrap().mods, Default::default());
        }
        controller.room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn manual_retry_keeps_known_targets_and_honors_restart() {
    use crate::steam::tests::{Server, response};
    for restart in [false, true] {
        let (_directory, cluster, controller) = running_controller().await;
        let workshop = loaded_mod_fixture(&cluster);
        seed_verification(&controller, 2);
        controller
            .manual_mod_update(restart, None, None, None)
            .await
            .unwrap();
        let action = controller
            .room
            .with_lock(|lock| {
                let mut state = PolicyState::load(lock)?;
                assert_eq!(state.mods.attempts, 0);
                assert_eq!(state.mods.targets, target("2"));
                let plan = Policy::load(lock)?.plan(&mut state, Utc::now(), &Inputs::default())?;
                state.save(lock)?;
                Ok(plan.action.unwrap())
            })
            .unwrap();
        controller
            .action(action, controller.interrupted.subscribe())
            .await
            .unwrap();
        assert_eq!(
            controller.policy_state().unwrap().mods.phase,
            ModPhase::Verifying
        );
        assert_eq!(controller.policy_state().unwrap().mods.attempts, 1);
        assert_eq!(
            *controller.exit.borrow(),
            if restart { None } else { Some(0) }
        );
        assert_eq!(controller.room.status().phase, Phase::Stopped);
        let controller = if restart {
            controller
        } else {
            let reopened = test_controller(controller.room.clone());
            reopened.initialize().unwrap();
            reopened
        };
        controller.start(None).await.unwrap();
        controller
            .check_mods(&Err(crate::steam::Error::Transport(
                crate::steam::TransportError::Connection,
            )))
            .await;
        assert_eq!(controller.room.status().phase, Phase::Running);
        assert_eq!(
            controller.policy_state().unwrap().mods.phase,
            ModPhase::Verifying
        );

        let server = Server::start(vec![response(200, "", &workshop)]).await;
        controller.check_mods(&Ok(server.client())).await;
        controller.stop(None, None, None).await.unwrap();
        let retry = controller
            .update_policy("test_plan", None, |lock, state| {
                let ModPhase::Retry { not_before } = state.mods.phase else {
                    panic!("the loaded version still differs");
                };
                Ok(Policy::load(lock)?
                    .plan(state, not_before, &Inputs::default())?
                    .action
                    .unwrap())
            })
            .unwrap();
        assert_eq!(retry, Action::UpdateMods { attempt: 2 });
        controller
            .action(retry, controller.interrupted.subscribe())
            .await
            .unwrap();
        assert_eq!(*controller.exit.borrow(), None);
        controller.room.shutdown_priority().await.unwrap();
    }
}

#[tokio::test]
async fn maintenance_origin_survives_restart_and_download_failure_then_links_manual_retry() {
    let (directory, cluster, controller) = running_controller().await;
    loaded_mod_fixture(&cluster);
    controller.stop(None, None, None).await.unwrap();
    seed_verification(&controller, 2);
    let mut events = controller
        .room
        .local_log()
        .events
        .subscribe_for_test(crate::rpc::StreamKind::Lifecycle);
    let automatic = controller.policy_state().unwrap().mods.origin.unwrap();
    assert_eq!(automatic.source, ModSource::ModAuto);
    controller.initialize().unwrap();
    assert_eq!(
        controller.policy_state().unwrap().mods.origin.as_ref(),
        Some(&automatic)
    );
    controller
        .invoke(room_request(Request::UpdateMods {
            restart: false,
            notice: None,
        }))
        .await
        .unwrap();
    let origin = controller.policy_state().unwrap().mods.origin.unwrap();
    assert_ne!(origin, automatic);
    assert_eq!(origin.source, ModSource::Rpc);
    let records = events.drain();
    let queued = records
        .iter()
        .find(|record| {
            record["event_name"] == "dst.mod.maintenance"
                && record["body"]["reason"] == "manual_request"
        })
        .unwrap();
    assert_eq!(
        queued["body"]["previous_origin"]["operation_id"],
        automatic.operation_id
    );
    assert_eq!(
        queued["attributes"]["dst.operation.id"],
        origin.operation_id
    );
    let action = controller
        .update_policy("test_plan", None, |lock, state| {
            Ok(Policy::load(lock)?
                .plan(state, Utc::now(), &Inputs::default())?
                .action
                .unwrap())
        })
        .unwrap();
    fs::write(
        directory.path().join("install/bin64/game.py"),
        "#!/usr/bin/env python3\nraise SystemExit(2)\n",
    )
    .unwrap();
    let error = controller
        .action(action, controller.interrupted.subscribe())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Internal);
    let state = controller.policy_state().unwrap();
    assert!(matches!(state.mods.phase, ModPhase::Retry { .. }));
    assert_eq!(state.mods.origin.as_ref(), Some(&origin));
    assert_eq!(state.mods.attempts, 1);
    assert_eq!(state.mods.targets, target("2"));
    assert_eq!(*controller.exit.borrow(), None);
    controller.initialize().unwrap();
    assert_eq!(
        controller.policy_state().unwrap().mods.origin.as_ref(),
        Some(&origin)
    );
    let records = events.drain();
    assert!(
        records
            .iter()
            .any(|record| record["body"]["phase"] == "finished"
                && record["body"]["outcome"] == "failure"
                && record["attributes"]["dst.operation.parent_id"] == origin.operation_id)
    );
    controller
        .update_policy("configuration", None, |_, state| {
            state.mods = Default::default();
            Ok(())
        })
        .unwrap();
    let records = events.drain();
    assert!(
        records
            .iter()
            .any(|record| record["body"]["reason"] == "cancelled"
                && record["body"]["origin"]["operation_id"] == origin.operation_id)
    );
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn only_explicit_configuration_removal_cancels_expected_participants() {
    let (_directory, cluster, controller) = running_controller().await;
    loaded_mod_fixture(&cluster);
    seed_verification(&controller, 1);
    controller.stop(None, None, None).await.unwrap();
    // A loaded Mod can come from dynamic Lua or historical configuration.
    fs::write(cluster.join("mods/modsettings.lua"), "").unwrap();
    for shard in ["Master", "Caves"] {
        fs::write(cluster.join(shard).join("modoverrides.lua"), "return {}\n").unwrap();
    }
    controller.initialize().unwrap();
    assert_eq!(controller.policy_state().unwrap().mods.targets, target("2"));
    let mut configuration = controller
        .room
        .with_lock(|lock| Ok(ClusterConfig::load(lock)?.into_value()))
        .unwrap();
    configuration["settings"]["cluster_name"] = json!("unrelated change");
    controller
        .invoke(configure_request(&configuration))
        .await
        .unwrap();
    assert_eq!(controller.policy_state().unwrap().mods.targets, target("2"));
    for shard in ["Master", "Caves"] {
        configuration["shards"][shard]["mods"] =
            json!({"entries":{"workshop-2189004162":{"enabled":true}}});
    }
    controller
        .invoke(configure_request(&configuration))
        .await
        .unwrap();
    configuration["shards"]["Caves"]["mods"] = json!({});
    controller
        .invoke(configure_request(&configuration))
        .await
        .unwrap();
    assert_eq!(
        controller.policy_state().unwrap().mods.targets[&2189004162].shards,
        ["Master".into()].into()
    );
    controller
        .invoke(room_request(Request::EditConfiguration {
            changes: vec![("/cluster/shards/Master/mods".into(), json!({}))],
            unset: vec![],
        }))
        .await
        .unwrap();
    assert!(controller.policy_state().unwrap().mods.targets.is_empty());
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn policy_changes_cancel_automatic_retries_and_preserve_manual_retries() {
    for (manual, field_edit) in [(false, false), (false, true), (true, false), (true, true)] {
        let (_directory, _cluster, controller) = running_controller().await;
        controller
            .room
            .with_lock(|lock| {
                let mut state = PolicyState::load(lock)?;
                if manual {
                    state.queue_mod_update(true)?;
                } else {
                    state.mods.enter_pending();
                }
                state.mods.phase = ModPhase::Retry {
                    not_before: Utc::now() + chrono::TimeDelta::minutes(5),
                };
                state.mods.attempts = 1;
                state.mods.targets = target("2");
                state.save(lock)
            })
            .unwrap();
        let request = if field_edit {
            let rejected = controller
                .invoke(room_request(Request::EditConfiguration {
                    changes: vec![("/cluster/settings/cluster_name".into(), json!("blocked"))],
                    unset: vec![],
                }))
                .await
                .unwrap_err();
            assert_eq!(rejected.code, ErrorCode::Busy);
            Request::EditConfiguration {
                changes: vec![("/policy/mod_auto_update".into(), json!(false))],
                unset: vec![],
            }
        } else {
            Request::SetPolicy {
                policy: Policy {
                    mod_auto_update: false,
                    ..Policy::default()
                },
            }
        };
        controller.invoke(room_request(request)).await.unwrap();
        let mut check_mods = Box::pin(controller.mod_check_requested.notified());
        assert!(futures::poll!(&mut check_mods).is_ready());
        controller.tick().await.unwrap();
        let state = controller.policy_state().unwrap();
        if manual {
            assert!(matches!(state.mods.phase, ModPhase::Retry { .. }));
            assert_eq!(state.mods.targets, target("2"));
            assert_eq!(state.mods.attempts, 1);
        } else {
            assert_eq!(state.mods, Default::default());
        }
        assert_eq!(controller.room.status().phase, Phase::Running);
        controller.room.shutdown_priority().await.unwrap();
    }
}

#[tokio::test]
async fn idle_continues_only_from_final_observations_of_every_shard() {
    let (_dir, cluster, controller) = running_controller().await;
    enable_idle_regeneration(&controller).await;
    // A player entered and left Caves after the last policy tick.
    let receipt = cluster.join("Caves/shutdown-presence.json");
    fs::write(&receipt, r#"{"observed_seconds":120,"idle_seconds":1}"#).unwrap();
    let before = Utc::now() - chrono::TimeDelta::seconds(1);
    controller.stop(None, None, None).await.unwrap();
    let closed = controller.policy_state().unwrap().closed_activity.unwrap();
    assert!(closed.last_active_at >= before && closed.last_active_at <= Utc::now());
    controller.start(None).await.unwrap();
    assert!(controller.policy_state().unwrap().closed_activity.is_none());
    controller.tick().await.unwrap();
    assert_eq!(
        controller.idle_clock.lock().unwrap().last,
        Some(closed.clone())
    );

    // Even a clean process exit cannot carry time past a missing final observation.
    fs::write(&receipt, "null").unwrap();
    controller.stop(None, None, None).await.unwrap();
    assert!(controller.policy_state().unwrap().closed_activity.is_none());
    controller.start(None).await.unwrap();
    controller.tick().await.unwrap();
    assert!(
        controller
            .idle_clock
            .lock()
            .unwrap()
            .last
            .as_ref()
            .unwrap()
            .last_active_at
            > closed.last_active_at
    );

    fs::remove_file(receipt).unwrap();
    controller.stop(None, None, None).await.unwrap();
    let closed = controller.policy_state().unwrap().closed_activity.unwrap();
    controller.start(None).await.unwrap();
    // A replacement Agent has only the state on disk after the game was reopened.
    *controller.idle_clock.lock().unwrap() = Default::default();
    controller.tick().await.unwrap();
    assert!(
        controller
            .idle_clock
            .lock()
            .unwrap()
            .last
            .as_ref()
            .unwrap()
            .last_active_at
            > closed.last_active_at
    );
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn shutting_down_the_agent_preserves_a_rejected_final_observation() {
    let (_dir, cluster, controller) = running_controller().await;
    enable_idle_regeneration(&controller).await;
    fs::write(
        cluster.join("Caves/shutdown-presence.json"),
        r#"{"observation_epoch":1}"#,
    )
    .unwrap();
    let context = OperationContext::new(Source::AgentShutdown, Layer::Policy, None);
    controller
        .perform_action(
            Action::Stop {
                reason: StopReason::Schedule,
                message: None,
            },
            &context,
        )
        .await
        .unwrap();
    assert!(controller.policy_state().unwrap().closed_activity.is_none());

    controller.shutdown_game(None, &context).await.unwrap();
    controller.record_stop().unwrap();
    assert!(controller.policy_state().unwrap().closed_activity.is_none());
}

async fn enable_idle_regeneration(controller: &Controller) -> Action {
    let inputs = controller.inputs(&controller.room.status()).await;
    let policy = Policy {
        mod_auto_update: false,
        idle_regeneration: true,
        ..Default::default()
    };
    controller.room.with_lock(|lock| policy.save(lock)).unwrap();
    let mut state = PolicyState::default();
    policy
        .plan(
            &mut state,
            Utc::now() - chrono::TimeDelta::hours(7),
            &inputs,
        )
        .unwrap();
    let candidate = policy
        .plan(&mut state, Utc::now(), &inputs)
        .unwrap()
        .action
        .unwrap();
    *controller.idle_clock.lock().unwrap() = state.clock;
    candidate
}

#[tokio::test]
async fn conflicting_shard_identity_blocks_idle_regeneration_and_saves_until_rechecked() {
    let (_directory, cluster, controller) = running_controller().await;
    enable_idle_regeneration(&controller).await;
    let response = cluster.join("Caves/connected-shards.json");
    let peers = json!([
        {"id":"3","name":"Caves","is_current":true,"ready":true},
        {"id":"1","is_current":false,"ready":true},
    ]);
    fs::write(&response, peers.to_string()).unwrap();
    controller.tick().await.unwrap();
    assert!(!controller.status().unwrap().ready_for_schedule());

    fs::remove_file(response).unwrap();
    let health = Envelope::new(Target::Shard("Caves".into()), Request::Health {}).unwrap();
    controller.invoke(health).await.unwrap();
    assert_save_requires_current_connections(&controller, &cluster).await;
    controller.room.shutdown().await.unwrap();
}

async fn assert_save_requires_current_connections(
    controller: &Arc<Controller>,
    cluster: &std::path::Path,
) {
    assert!(!controller.status().unwrap().ready_for_schedule());
    let save = room_request(Request::Save {});
    let error = controller.invoke(save.clone()).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::NotReady);
    assert!(!cluster.join("save-request").exists());
    assert!(!cluster.join("reload-request").exists());

    controller.tick().await.unwrap();
    assert!(controller.status().unwrap().ready_for_schedule());
    controller.invoke(save).await.unwrap();
    assert!(cluster.join("save-request").exists());
    assert!(!cluster.join("reload-request").exists());
}

#[tokio::test]
async fn failed_policy_writes_preserve_clocks_and_do_not_signal_an_opening() {
    let (_directory, cluster, controller) = running_controller().await;
    enable_idle_regeneration(&controller).await;
    let previous = controller.idle_clock.lock().unwrap().clone();
    controller
        .room
        .with_lock(|lock| {
            // Disabling automatic updates must clear the pending task on disk.
            let mut state = PolicyState::default();
            state.mods.enter_pending();
            state.save(lock)?;
            one_hour_window(-30).save(lock)
        })
        .unwrap();
    let staging = cluster.join(".dst-config-write.tmp");
    fs::create_dir(&staging).unwrap();
    controller.tick().await.unwrap_err();
    assert_eq!(*controller.idle_clock.lock().unwrap(), previous);
    assert!(controller.last_tick.lock().unwrap().is_none());
    assert_eq!(
        controller.policy_state().unwrap().mods.phase,
        ModPhase::Pending
    );
    assert!(futures::poll!(Box::pin(controller.changed.notified())).is_pending());
    fs::remove_dir(staging).unwrap();
    controller.tick().await.unwrap();
    assert!(
        !controller
            .room
            .reader()
            .read_state()
            .unwrap()
            .contains_key("policy_state")
    );
    assert!(futures::poll!(Box::pin(controller.changed.notified())).is_ready());
    controller.tick().await.unwrap();
    assert!(futures::poll!(Box::pin(controller.changed.notified())).is_pending());
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn automatic_regeneration_rechecks_recent_visits_observation_and_current_day() {
    for (shard, observation) in [
        ("Caves", json!({"idle_seconds":0.25, "observed_seconds":30})),
        ("Caves", json!({"observation_epoch":1})),
        ("Master", json!({"day":9})),
    ] {
        let (_dir, cluster, controller) = running_controller().await;
        let candidate = enable_idle_regeneration(&controller).await;
        let previous = controller.idle_clock.lock().unwrap().last.clone().unwrap();
        fs::write(
            cluster.join(shard).join("presence.json"),
            observation.to_string(),
        )
        .unwrap();
        let context = OperationContext::new(Source::IdleRegeneration, Layer::Policy, None);
        let before = Utc::now() - chrono::TimeDelta::seconds(1);
        assert_eq!(
            controller
                .perform_action(candidate, &context)
                .await
                .unwrap(),
            "skipped"
        );
        assert!(!cluster.join("reload-request").exists());
        let last = controller.idle_clock.lock().unwrap().last.clone().unwrap();
        if observation.get("day").is_some() {
            assert_eq!(last, previous);
        } else {
            assert!(last.last_active_at >= before);
        }

        // An administrator asking for an empty room may regenerate immediately.
        controller
            .invoke(room_request(Request::Regenerate {
                expected_session_id: Some("S_Master".into()),
                require_empty: Some(true),
            }))
            .await
            .unwrap();
        let submitted: Value =
            serde_json::from_slice(&fs::read(cluster.join("reload-request")).unwrap()).unwrap();
        assert_eq!(submitted["id"], 1);
        controller.room.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn busy_tick_during_a_stop_notice_preserves_idle_until_the_final_receipts() {
    let (_dir, cluster, controller) = running_controller().await;
    enable_idle_regeneration(&controller).await;
    let previous = controller.idle_clock.lock().unwrap().last.clone();
    let stopping = {
        let controller = controller.clone();
        tokio::spawn(async move {
            let request = Request::Stop {
                notice: Some(model::Countdown {
                    template: "Closing in {remaining}".into(),
                    delay: 35.0,
                    interval: 30.0,
                    parameters: Default::default(),
                }),
            };
            controller.invoke(room_request(request)).await
        })
    };
    wait_for(|| cluster.join("announcements").exists()).await;
    controller.tick().await.unwrap();
    assert!(controller.room.finish_stop_notice());
    stopping.await.unwrap().unwrap();
    assert_eq!(controller.policy_state().unwrap().closed_activity, previous);
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn regeneration_requires_observations_from_the_current_worlds() {
    let (_dir, cluster, controller) = running_controller().await;
    let candidate = enable_idle_regeneration(&controller).await;
    let stale = cluster.join("Caves/presence.json");
    fs::write(&stale, r#"{"session_id":"old-world"}"#).unwrap();
    let inputs = controller.inputs(&controller.room.status()).await;
    assert!(!inputs.presence.contains_key("Caves"));
    fs::remove_file(stale).unwrap();

    let hold = cluster.join("Master/hold-presence");
    fs::write(&hold, "").unwrap();
    let running = controller.clone();
    let task = tokio::spawn(async move {
        let context = OperationContext::new(Source::IdleRegeneration, Layer::Policy, None);
        running.perform_action(candidate, &context).await
    });
    // Caves already answered. Its Lua runtime now reloads during the Master read.
    wait_for(|| cluster.join("Master/presence-waiting").exists()).await;
    fs::write(cluster.join("Caves/reload-during-runtime"), "").unwrap();
    let request = Envelope::new(Target::Shard("Caves".into()), Request::Runtime {}).unwrap();
    assert_eq!(
        controller.invoke(request).await.unwrap_err().code,
        ErrorCode::StaleReference
    );
    wait_for(|| {
        controller.room.status().shards.iter().any(|shard| {
            shard.name == "Caves"
                && shard.readiness.control_ready
                && shard.identity.as_ref().is_some_and(|id| id.generation == 2)
        })
    })
    .await;
    fs::remove_file(hold).unwrap();
    assert_eq!(task.await.unwrap().unwrap(), "skipped");
    assert_save_requires_current_connections(&controller, &cluster).await;
    controller.room.shutdown().await.unwrap();
}

#[tokio::test]
async fn busy_master_keeps_the_last_idle_observation_for_a_fresh_attempt() {
    let (_dir, cluster, controller) = running_controller().await;
    let candidate = enable_idle_regeneration(&controller).await;
    let previous = controller.idle_clock.lock().unwrap().last.clone();
    let hold = cluster.join("Master/hold-presence");
    fs::write(&hold, "").unwrap();
    let context = OperationContext::new(Source::IdleRegeneration, Layer::Policy, None);
    let attempt = {
        let controller = controller.clone();
        let context = context.clone();
        let candidate = candidate.clone();
        tokio::spawn(async move { controller.perform_action(candidate, &context).await })
    };
    wait_for(|| cluster.join("Master/presence-waiting").exists()).await;
    let mut query = Box::pin(
        controller
            .invoke(Envelope::new(Target::Shard("Master".into()), Request::World {}).unwrap()),
    );
    assert!(futures::poll!(&mut query).is_pending());
    fs::remove_file(hold).unwrap();
    assert_eq!(attempt.await.unwrap().unwrap_err().code, ErrorCode::Busy);
    assert!(!cluster.join("reload-request").exists());
    assert_eq!(controller.idle_clock.lock().unwrap().last, previous);
    query.await.unwrap();
    controller
        .perform_action(candidate, &context)
        .await
        .unwrap();
    assert!(cluster.join("reload-request").exists());
    controller.room.shutdown().await.unwrap();
}

use crate::test_support::{GAME_FIXTURE, wait_for, write_executable, write_marker};

#[tokio::test]
async fn policy_queries_allow_mutations_and_discard_the_earlier_idle_observation() {
    let (_directory, cluster, controller) = running_controller().await;
    enable_idle_regeneration(&controller).await;
    let previous = controller.idle_clock.lock().unwrap().clone();
    let hold = cluster.join("Caves/hold-presence");
    fs::write(&hold, "").unwrap();
    let tick = {
        let controller = controller.clone();
        tokio::spawn(async move { controller.tick().await })
    };
    wait_for(|| cluster.join("Caves/presence-waiting").exists()).await;
    // Master reported an idle room. It can still accept writes while Caves is answering.
    controller
        .invoke(
            Envelope::new(
                Target::Shard("Master".into()),
                Request::ExecuteJson {
                    source: "return true".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let mut changed = Box::pin(controller.changed.notified());
    assert!(futures::poll!(&mut changed).is_pending());
    drop(changed);
    fs::remove_file(hold).unwrap();
    tick.await.unwrap().unwrap();
    assert!(!cluster.join("reload-request").exists());
    assert_eq!(*controller.idle_clock.lock().unwrap(), previous);

    // Current observations still trigger the intended idle policy.
    let hold = cluster.join("Master/hold-regenerate");
    fs::write(&hold, "").unwrap();
    controller.tick().await.unwrap();
    wait_for(|| cluster.join("Master/regenerate-waiting").exists()).await;
    assert!(
        controller
            .idle_clock
            .lock()
            .unwrap()
            .last
            .as_ref()
            .unwrap()
            .last_active_at
            > previous.last.unwrap().last_active_at
    );
    let pending = controller.status().unwrap().room.operations;
    let current = pending.current.unwrap();
    assert_eq!(current.method, "regenerate");
    fs::remove_file(hold).unwrap();
    wait_for(|| {
        controller.room.status().phase == Phase::Running
            && controller.room.status().shards.iter().all(|shard| {
                shard
                    .identity
                    .as_ref()
                    .is_some_and(|identity| identity.session_id.ends_with("_NEW"))
            })
            && controller.mutation.available_permits() == 1
    })
    .await;
    let completed = controller.status().unwrap().room.operations;
    assert!(completed.current.is_none());
    assert_eq!(completed.last.unwrap().id, current.id);
    controller.room.shutdown().await.unwrap();
}

#[tokio::test]
async fn policy_discards_observations_when_a_generation_changes_in_the_same_session() {
    async fn advance(duration: Duration) {
        tokio::time::pause();
        tokio::time::advance(duration).await;
        tokio::time::resume();
    }

    let (_directory, cluster, controller) = running_controller().await;
    controller
        .room
        .with_lock(|lock| {
            lock.update_state(|document| {
                document.insert("recovery".into(), json!({"used":true}));
                Ok(())
            })
        })
        .unwrap();
    enable_idle_regeneration(&controller).await;
    let previous = controller.idle_clock.lock().unwrap().clone();
    advance(recovery::STABLE_RESET - Duration::from_secs(60)).await;
    let hold = cluster.join("Master/hold-presence");
    fs::write(&hold, "").unwrap();
    let tick = {
        let controller = controller.clone();
        tokio::spawn(async move { controller.tick().await })
    };
    wait_for(|| cluster.join("Master/presence-waiting").exists()).await;
    let reload = json!({"id":1,"regenerate":false,"snapshot_id":4});
    fs::write(cluster.join("reload-request"), reload.to_string()).unwrap();
    wait_for(|| controller.room.driver_states()["Caves"].generation == Some(2)).await;
    let runtime = controller
        .invoke(Envelope::new(Target::Shard("Caves".into()), Request::Runtime {}).unwrap())
        .await
        .unwrap();
    assert!(matches!(runtime, RoomReply::Native(data) if data["session_id"] == "S_Caves"));
    wait_for(|| {
        controller.room.status().shards.iter().any(|shard| {
            shard.name == "Caves"
                && shard.identity.as_ref().is_some_and(|identity| {
                    identity.generation == 2 && identity.session_id == "S_Caves"
                })
        })
    })
    .await;
    fs::remove_file(hold).unwrap();
    tick.await.unwrap().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(cluster.join("reload-request")).unwrap())
            .unwrap(),
        reload
    );
    assert_eq!(*controller.idle_clock.lock().unwrap(), previous);
    advance(Duration::from_secs(61)).await;
    controller.tick().await.unwrap();
    assert!(
        controller
            .idle_clock
            .lock()
            .unwrap()
            .last
            .as_ref()
            .unwrap()
            .last_active_at
            > previous.last.unwrap().last_active_at
    );
    assert!(matches!(
        controller.recovery().unwrap(),
        recovery::RecoveryState::Used { .. }
    ));
    advance(recovery::STABLE_RESET).await;
    controller.tick().await.unwrap();
    assert!(!matches!(
        controller.recovery().unwrap(),
        recovery::RecoveryState::Used { .. }
    ));
    controller.room.shutdown().await.unwrap();
}

fn one_hour_window(starts_in_minutes: i64) -> Policy {
    let start = Utc::now() + chrono::TimeDelta::minutes(starts_in_minutes);
    let end = start + chrono::TimeDelta::hours(1);
    serde_json::from_value(json!({
            "timezone":"UTC", "mod_auto_update":false,
            "schedule":[{"start":start.format("%H:%M").to_string(),"end":end.format("%H:%M").to_string()}],
        })).unwrap()
}

#[tokio::test]
async fn closing_ticks_announce_each_minute_once_without_touching_the_room_file() {
    use std::os::unix::fs::MetadataExt;

    let (_directory, cluster, controller) = running_controller().await;
    controller
        .room
        .with_lock(|lock| one_hour_window(-55).save(lock))
        .unwrap();
    let path = cluster.join(crate::files::STATE_FILE);
    let inode = fs::metadata(&path).unwrap().ino();
    for _ in 0..3 {
        controller.tick().await.unwrap();
        drop(controller.mutation.acquire().await.unwrap());
    }
    let notices = fs::read_to_string(cluster.join("announcements")).unwrap();
    let mut messages = std::collections::BTreeSet::new();
    for line in notices.lines() {
        let notice: Value = serde_json::from_str(line).unwrap();
        assert!(messages.insert(notice["message"].as_str().unwrap().to_owned()));
    }
    assert!(!messages.is_empty());
    assert_eq!(fs::metadata(path).unwrap().ino(), inode);
    controller.room.shutdown_priority().await.unwrap();
}

#[tokio::test]
async fn scheduled_closing_finishes_an_accepted_stop_or_restart() {
    for restart in [false, true] {
        let (_directory, cluster, controller) = running_controller().await;
        let notice = Some(model::Countdown {
            template: "Closing in {remaining}".into(),
            delay: 120.0,
            interval: 30.0,
            parameters: Default::default(),
        });
        let request = if restart {
            Request::Restart { notice }
        } else {
            Request::Stop { notice }
        };
        let worker = {
            let controller = controller.clone();
            tokio::spawn(async move { controller.invoke(room_request(request)).await })
        };
        wait_for(|| cluster.join("announcements").exists()).await;
        controller
            .room
            .with_lock(|lock| one_hour_window(180).save(lock))
            .unwrap();
        controller.tick().await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if restart {
            assert!(matches!(
                result,
                RoomReply::Restarted { restart: false, .. }
            ));
        }
        assert_eq!(*controller.exit.borrow(), (!restart).then_some(0));
        assert_eq!(controller.room.status().phase, Phase::Stopped);
        for name in ["Master", "Caves"] {
            assert_eq!(
                fs::read_to_string(cluster.join(name).join("native-lifecycle")).unwrap(),
                "start\nshutdown\nshutdown_save\n"
            );
        }
        controller.room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn failed_scheduled_closing_waits_for_the_next_tick() {
    let (_directory, _cluster, controller) = running_controller().await;
    controller
        .room
        .with_lock(|lock| one_hour_window(180).save(lock))
        .unwrap();
    let held = controller.mutation.clone().acquire_owned().await.unwrap();
    controller.tick().await.unwrap();
    assert!(controller.closing_game.load(Ordering::Acquire));
    controller
        .interrupted
        .send_modify(|revision| *revision += 1);
    drop(held);
    wait_for(|| !controller.closing_game.load(Ordering::Acquire)).await;
    assert_eq!(controller.room.status().phase, Phase::Running);
    assert_eq!(
        controller.error.lock().unwrap().as_deref(),
        Some("scheduled operation was interrupted")
    );
    let mut changed = Box::pin(controller.changed.notified());
    assert!(futures::poll!(&mut changed).is_pending());
    drop(changed);
    controller.tick().await.unwrap();
    wait_for(|| controller.room.status().phase == Phase::Stopped).await;
    controller.room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn scheduled_closing_interrupts_a_long_announcement_and_rejects_a_restart() {
    let (_directory, cluster, controller) = running_controller().await;
    let room = &controller.room;
    let identities: Vec<_> = room
        .driver_states()
        .into_values()
        .map(|state| (state.pid, state.nonce))
        .collect();
    room.with_lock(|lock| one_hour_window(180).save(lock))
        .unwrap();

    let announcing = controller.clone();
    let prior_operation = tokio::spawn(async move {
        announcing
            .invoke(room_request(Request::Announce {
                message: "still playing".into(),
                count: 2,
                interval: 90.0,
            }))
            .await
    });
    wait_for(|| cluster.join("announcements").exists()).await;
    controller.tick().await.unwrap();
    assert!(controller.closing_game.load(Ordering::Acquire));
    let rejected = controller
        .invoke(room_request(Request::Restart { notice: None }))
        .await
        .unwrap_err();
    assert_eq!(rejected.code, ErrorCode::Busy);
    assert_eq!(
        prior_operation.await.unwrap().unwrap_err().code,
        ErrorCode::Unknown
    );
    wait_for(|| {
        room.status().phase == Phase::Stopped && controller.mutation.available_permits() == 1
    })
    .await;
    assert_eq!(*controller.exit.borrow(), None);
    let stopped: Vec<_> = room.driver_states().into_values().collect();
    assert_eq!(
        stopped
            .iter()
            .map(|state| (state.pid, state.nonce.clone()))
            .collect::<Vec<_>>(),
        identities
    );
    assert!(
        stopped
            .iter()
            .all(|state| !state.running
                && state.exit.as_ref().is_some_and(|exit| exit.output_drained))
    );
    assert!(controller.room.last_failure().is_none());
    for shard in ["Master", "Caves"] {
        assert_eq!(
            fs::read_to_string(cluster.join(shard).join("native-lifecycle")).unwrap(),
            "start\nshutdown\nshutdown_save\n"
        );
    }
    // A canceled policy wait can leave Updating persisted after the room's
    // retained worker has reaped its updater; closing must finish that attempt.
    room.with_lock(|lock| {
        let mut state = PolicyState::load(lock)?;
        state.mods.enter_pending();
        state.mods.phase = ModPhase::Updating;
        state.mods.attempts = 1;
        state.save(lock)
    })
    .unwrap();
    controller.record_stop().unwrap();
    let maintenance = controller.policy_state().unwrap().mods;
    assert!(matches!(maintenance.phase, ModPhase::Retry { .. }));
    assert_eq!(maintenance.attempts, 1);
    room.with_lock(|lock| one_hour_window(-30).save(lock))
        .unwrap();
    controller.tick().await.unwrap();
    wait_for(|| {
        room.status().phase == Phase::Running && controller.mutation.available_permits() == 1
    })
    .await;
    assert_eq!(*controller.exit.borrow(), None);
    for (old, new) in stopped.iter().zip(room.driver_states().into_values()) {
        assert!(new.ready && new.running);
        assert_ne!(old.nonce, new.nonce);
    }
    room.shutdown_priority().await.unwrap();
    room.close_telemetry().await.unwrap();
}

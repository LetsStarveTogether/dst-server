//! Real subprocess fixtures verify room ownership without launching or editing a live game.
use dst_server::{
    ClusterConfig,
    runtime::driver::{DriverControl, DriverOptions, RecoveryRequest},
    runtime::files::RoomLock,
    runtime::model::{
        Countdown, CountdownParameter, Envelope, ErrorCode, Outcome, Phase, Request, StopResult,
        Target,
    },
    runtime::room::{Room, RoomReply},
    runtime::rpc::EventHub,
};
use serde_json::{Value, json};
use std::{fs, sync::Arc, time::Duration};
use tokio::time::{sleep, timeout};

#[path = "fixtures/cluster.rs"]
mod cluster_fixture;

async fn room() -> (tempfile::TempDir, Arc<Room>) {
    room_with_shards(&[("Master", 1, 19100), ("Caves", 2, 19200)]).await
}

async fn room_with_shards(shards: &[(&str, u16, u16)]) -> (tempfile::TempDir, Arc<Room>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cluster");
    cluster_fixture::create_cluster(&root, "test-room-key", shards, true);
    let game = temp.path().join("game.py");
    cluster_fixture::write_executable(&game, cluster_fixture::GAME);
    let room = Room::open(
        &root,
        &game,
        DriverOptions::default(),
        EventHub::default(),
        Default::default(),
    )
    .await
    .unwrap();
    (temp, room)
}
async fn invoke(
    room: &Arc<Room>,
    request: Request,
) -> dst_server::runtime::model::Result<serde_json::Value> {
    room.invoke(Envelope::new(Target::Room, request).unwrap())
        .await
        .and_then(RoomReply::into_value)
}
async fn until(room: &Arc<Room>, condition: impl Fn() -> bool) {
    timeout(Duration::from_secs(5), async {
        while !condition() {
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("room condition");
    assert!(
        room.status().operations.current.is_none()
            || matches!(
                room.status().phase,
                Phase::Running | Phase::Starting | Phase::Stopping
            )
    );
}

#[tokio::test]
async fn repeated_start_and_restart_keep_status_history_bounded() {
    let (_temp, room) = room().await;
    for _ in 0..32 {
        assert_eq!(
            invoke(&room, Request::Start {}).await.unwrap()["phase"],
            "running"
        );
    }
    assert_eq!(
        invoke(&room, Request::Restart { notice: None })
            .await
            .unwrap()["phase"],
        "running"
    );
    let status = invoke(&room, Request::Status {}).await.unwrap();
    assert_eq!(status["operations"]["last"]["method"], "restart");
    assert!(status["operations"]["last"]["completed_at_ns"].is_u64());
    assert!(status["operations"]["last"]["error"].is_null());
    assert!(serde_json::to_vec(&status).unwrap().len() < 16 * 1024);
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn start_waits_for_native_sync_during_runtime_and_connection_checks() {
    for method in ["runtime", "connected_shards"] {
        let (temp, room) = room().await;
        let caves = temp.path().join("cluster/Caves");
        fs::write(caves.join(format!("reload-during-{method}")), "").unwrap();
        timeout(Duration::from_secs(5), invoke(&room, Request::Start {}))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(room.status().phase, Phase::Running);
        assert!(!room.requires_container_restart());
        let states = room.driver_states();
        assert!(states.values().all(|state| state.ready));
        assert_eq!(states["Caves"].generation, Some(2));
        assert_eq!(
            fs::read_to_string(caves.join("native-lifecycle")).unwrap(),
            "start\nreload\n"
        );
        room.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn start_records_the_shard_and_check_that_failed_identity_validation() {
    let runtime = |id: &str, master: bool| {
        json!({"ok":true, "data":{
            "session_id":"S_Caves", "snapshot":5, "shard_id":id, "is_master_shard":master
        }})
    };
    for (file, reply, command, code) in [
        (
            "connected-shards.json",
            json!([]),
            "connected_shards",
            ErrorCode::Protocol,
        ),
        (
            "runtime-response.json",
            runtime("3", false),
            "connected_shards",
            ErrorCode::Conflict,
        ),
        (
            "runtime-response.json",
            runtime("2", true),
            "runtime",
            ErrorCode::Conflict,
        ),
    ] {
        let (temp, room) = room().await;
        fs::write(
            temp.path().join("cluster/Caves").join(file),
            reply.to_string(),
        )
        .unwrap();
        let error = invoke(&room, Request::Start {}).await.unwrap_err();
        assert_eq!(error.code, code, "{reply}");
        assert_eq!(error.details()["command"], command);
        assert_eq!(error.details()["shards"], json!(["Caves"]));
        let failure = room.last_failure().unwrap();
        assert_eq!(
            failure.trigger.stage,
            dst_server::runtime::FailureStage::Startup
        );
        assert_eq!(failure.trigger.command.as_deref(), Some(command));
        assert_eq!(failure.trigger.code, Some(code));
        assert!(failure.shards["Caves"].failed);
        assert!(!failure.shards["Master"].failed);
        assert!(failure.complete);
        assert_eq!(
            failure.classification,
            dst_server::runtime::Failure::Unknown
        );
    }
}

#[tokio::test]
async fn invalid_launch_options_fail_before_starting_games() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cluster");
    fs::create_dir_all(root.join("Master")).unwrap();
    fs::write(root.join("cluster.ini"), "").unwrap();
    fs::write(root.join("Master/server.ini"), "[SHARD]\nis_master=true\n").unwrap();
    for control in [
        DriverControl::CaptureGeneration,
        DriverControl::Recovery(RecoveryRequest::Catalog { session_id: None }),
    ] {
        let options = DriverOptions {
            control,
            ..Default::default()
        };
        let error = Room::open(
            &root,
            temp.path().join("game"),
            options,
            EventHub::default(),
            Default::default(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(error.code, ErrorCode::Invalid);
        assert_eq!(error.details()["field"], "control");
    }
    assert!(!temp.path().join("cluster/Master/native-lifecycle").exists());
    assert!(!temp.path().join("cluster/Caves/native-lifecycle").exists());
}

#[tokio::test]
async fn preparation_failure_does_not_reuse_a_previous_driver() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let previous_attempt = room.status().operations.last.unwrap().id;
    invoke(&room, Request::Stop { notice: None }).await.unwrap();
    let stopped = room.reader().read_state().unwrap();
    invoke(&room, Request::Stop { notice: None }).await.unwrap();
    assert_eq!(room.reader().read_state().unwrap(), stopped);
    fs::write(
        temp.path()
            .join("cluster/mods/dedicated_server_mods_setup.lua"),
        "ServerModSetup(",
    )
    .unwrap();
    assert!(invoke(&room, Request::Start {}).await.is_err());
    assert!(room.driver_states().is_empty());
    assert_eq!(room.reader().read_state().unwrap(), stopped);
    let record = room.last_failure().unwrap();
    assert_ne!(json!(record.attempt_id), previous_attempt);
    assert_eq!(
        record.trigger.stage,
        dst_server::runtime::FailureStage::Prepare
    );
    assert!(
        record
            .shards
            .values()
            .all(|shard| shard.process_id.is_none() && shard.exit.is_none())
    );
    assert!(matches!(
        record.classification,
        dst_server::runtime::Failure::Unknown
    ));
    assert!(record.complete);
}

#[tokio::test]
async fn save_uses_master_snapshot_and_rejects_ahead_secondaries_before_writing() {
    let (temp, room) = room().await;
    fs::write(temp.path().join("cluster/Master/initial-snapshot"), "7").unwrap();
    fs::write(temp.path().join("cluster/Caves/initial-snapshot"), "0").unwrap();
    // A Mod can fail after c_save schedules a write. The host still needs its target.
    fs::write(
        temp.path().join("cluster/Master/save-response.json"),
        r#"{"ok":false,"error":"indeterminate"}"#,
    )
    .unwrap();
    invoke(&room, Request::Start {}).await.unwrap();
    let receipt = invoke(&room, Request::SaveMapSnapshot {}).await.unwrap();
    assert_eq!(
        receipt,
        json!({
            "snapshot_id": 7, "sessions_by_shard": {"Master":"S_Master","Caves":"S_Caves"}
        })
    );
    let request: Value =
        serde_json::from_slice(&fs::read(temp.path().join("cluster/save-request")).unwrap())
            .unwrap();
    assert_eq!(request["snapshot_id"], 7);
    assert_eq!(request["id"], 1);
    room.shutdown().await.unwrap();

    let (temp, room) = self::room().await;
    fs::write(temp.path().join("cluster/Caves/initial-snapshot"), "7").unwrap();
    invoke(&room, Request::Start {}).await.unwrap();
    let error = invoke(&room, Request::Save {}).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(error.details()["shard"], "Caves");
    assert!(!temp.path().join("cluster/save-request").exists());
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn save_rejects_invalid_runtime_before_writing() {
    let (temp, room) = room().await;
    let root = temp.path().join("cluster");
    invoke(&room, Request::Start {}).await.unwrap();
    let initial = room.driver_states();
    for data in [
        json!(["S_Master", 5, "1", true]),
        json!({"session_id":"../x","snapshot":5,"shard_id":"1","is_master_shard":true}),
        json!({"session_id":"S_Master","snapshot":5,"shard_id":"","is_master_shard":true}),
        json!({"session_id":"S_Master","snapshot":-1,"shard_id":"1","is_master_shard":true}),
    ] {
        fs::write(
            root.join("Master/runtime-response.json"),
            json!({"ok":true,"data":data}).to_string(),
        )
        .unwrap();
        let error = invoke(&room, Request::Save {}).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Protocol, "{data}");
        assert_eq!(error.details()["command"], "runtime");
        assert_eq!(
            room.driver_states()["Master"].runtime,
            initial["Master"].runtime
        );
        assert!(!root.join("save-request").exists());
    }
    let mut runtime = initial["Master"].runtime.clone().unwrap();
    for snapshot in [0, u64::from(u32::MAX) + 1] {
        runtime.snapshot = snapshot;
        fs::write(
            root.join("Master/runtime-response.json"),
            json!({"ok":true,"data":runtime}).to_string(),
        )
        .unwrap();
        for request in [Request::SaveMapSnapshot {}, Request::Save {}] {
            let error = invoke(&room, request).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::Protocol, "{snapshot}");
            assert!(!root.join("save-request").exists());
        }
        assert_eq!(
            room.driver_states()["Master"].runtime.as_ref(),
            Some(&runtime)
        );
    }
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn probe_requires_a_coordinated_save_on_disk() {
    for (secondary, expected) in [(6, Some("ahead")), (4, Some("deadline")), (4, None)] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cluster");
        cluster_fixture::create_cluster(
            &root,
            "test-room-key",
            &[("Master", 1, 19100), ("Caves", 2, 19200)],
            true,
        );
        let game = temp.path().join("game.py");
        cluster_fixture::write_executable(&game, cluster_fixture::GAME);
        fs::write(root.join(".dst-rust-probe"), "").unwrap();
        fs::write(root.join("Caves/initial-snapshot"), secondary.to_string()).unwrap();
        if expected.is_none() {
            for name in ["Master", "Caves"] {
                fs::write(
                    root.join(format!("{name}/save/session/S_{name}/0000000005")),
                    "world",
                )
                .unwrap();
            }
        }
        let result =
            dst_server::tools::probe::run(&root, &game, 2, 1, std::future::pending()).await;
        if let Some(reason) = expected {
            let failure = result.unwrap_err();
            assert!(format!("{failure:#}").contains(reason), "{failure:#}");
        } else {
            assert_eq!(result.unwrap()["rounds"][0]["saved_snapshot"], 5);
        }
        let path = root.join("save-request");
        if secondary > 5 {
            assert!(!path.exists());
        } else {
            let request: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(
                request["arguments"],
                json!({"session_id":"S_Master","snapshot_id":5})
            );
        }
    }
}

#[tokio::test]
async fn interrupted_stop_finishes_cleanup_and_retains_its_exit_reports() {
    for force in [false, true] {
        let (temp, room) = room().await;
        invoke(&room, Request::Start {}).await.unwrap();
        if force {
            fs::write(temp.path().join("cluster/hang-shutdown"), "").unwrap();
        }
        let copy = room.clone();
        let stopping =
            tokio::spawn(async move { invoke(&copy, Request::Stop { notice: None }).await });
        until(&room, || room.status().phase == Phase::Stopping).await;
        let copy = room.clone();
        let interrupt = tokio::spawn(async move {
            if force {
                copy.kill().await
            } else {
                copy.shutdown_priority().await
            }
        });
        let error = stopping.await.unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::Unknown);
        assert!(
            room.driver_states().values().all(|state| !state.running
                && state.exit.as_ref().is_some_and(|exit| exit.output_drained))
        );
        let cleanup: StopResult = if force {
            assert_eq!(error.details()["cleanup"]["status"], "failure");
            assert_eq!(
                error.details()["cleanup"]["error"]["code"],
                "partial_failure"
            );
            serde_json::from_value(error.details()["cleanup"]["error"]["details"].clone()).unwrap()
        } else {
            assert_eq!(error.details()["cleanup"]["status"], "success");
            serde_json::from_value(error.details()["cleanup"]["value"].clone()).unwrap()
        };
        for shard in cleanup.shards {
            if force {
                let Outcome::Failure { error } = shard.result else {
                    panic!("interrupted Stop accepted forced termination");
                };
                assert_eq!(error.details()["stopped"]["returncode"], -libc::SIGKILL);
                assert_eq!(error.details()["stopped"]["forced"], true);
                assert_eq!(error.details()["stopped"]["output_drained"], true);
            } else {
                assert!(
                    matches!(shard.result, Outcome::Success { value } if !value.forced && value.output_drained)
                );
            }
        }
        let stopped = interrupt.await.unwrap().unwrap();
        assert!(stopped.shards.iter().all(|shard| matches!(&shard.result, Outcome::Success { value } if value.forced == force && value.output_drained)));
        if force {
            assert!(stopped.shards.iter().all(|shard| matches!(&shard.result, Outcome::Success { value } if value.returncode == Some(-libc::SIGKILL))));
        }
        assert_eq!(room.status().phase, Phase::Stopped);
        assert_eq!(room.requires_container_restart(), force);
    }
}

#[tokio::test]
async fn stop_rejects_abnormal_exits_and_retains_every_shard_report() {
    for mode in ["exit", "signal", "protocol"] {
        let (temp, room) = room().await;
        invoke(&room, Request::Start {}).await.unwrap();
        let pids: Vec<_> = room
            .driver_states()
            .values()
            .map(|state| state.pid)
            .collect();
        fs::write(temp.path().join("cluster/Caves/shutdown-mode"), mode).unwrap();
        let error = invoke(&room, Request::Stop { notice: None })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::PartialFailure, "{mode}");
        let stopped: StopResult = serde_json::from_value(error.details()).unwrap();
        assert_eq!(stopped.shards.len(), 2);
        for shard in stopped.shards {
            if shard.shard == "Master" {
                assert!(
                    matches!(shard.result, Outcome::Success { value } if value.returncode == Some(0) && !value.forced && value.output_drained)
                );
                continue;
            }
            let Outcome::Failure { error } = shard.result else {
                panic!("Stop accepted {mode} exit");
            };
            assert_eq!(error.details()["stopped"]["output_drained"], true);
            match mode {
                "exit" | "signal" => {
                    assert_eq!(error.code, ErrorCode::Transport);
                    assert_eq!(
                        error.details()["stopped"]["returncode"],
                        if mode == "exit" { 7 } else { -libc::SIGABRT },
                    );
                    assert_eq!(error.details()["stopped"]["forced"], false);
                }
                "protocol" => assert_eq!(error.code, ErrorCode::Protocol),
                _ => unreachable!(),
            }
        }
        assert_eq!(room.status().phase, Phase::Failed);
        assert_eq!(room.status().error, Some(error));
        assert!(room.requires_container_restart());
        assert!(
            room.driver_states().values().all(|state| !state.running
                && state.exit.as_ref().is_some_and(|exit| exit.output_drained))
        );
        for pid in pids {
            assert_eq!(unsafe { libc::kill(pid as i32, 0) }, -1);
        }
    }
}

#[tokio::test]
async fn pause_reports_native_booleans_and_keeps_partial_failures_per_shard() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let pause =
        |target| room.invoke(Envelope::new(target, Request::Pause { paused: true }).unwrap());
    let master = Target::Shard("Master".into());
    let response = temp.path().join("cluster/Master/pause-response.json");
    fs::write(&response, r#"{"ok":true,"data":false}"#).unwrap();
    assert!(matches!(
        pause(master.clone()).await.unwrap(),
        RoomReply::Bool(false)
    ));
    let RoomReply::Shards(shards) = pause(Target::Room).await.unwrap() else {
        panic!("expected shard results");
    };
    assert_eq!(shards.len(), 2);
    for shard in shards {
        assert!(
            matches!(shard.result, Outcome::Success { value: Value::Bool(ok) } if ok == (shard.shard != "Master"))
        );
    }
    fs::write(response, r#"{"ok":true,"data":"false"}"#).unwrap();
    assert_eq!(pause(master).await.unwrap_err().code, ErrorCode::Protocol);
    let error = pause(Target::Room).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::PartialFailure);
    let shards: Vec<dst_server::runtime::model::ShardResult> =
        serde_json::from_value(error.details()["shards"].clone()).unwrap();
    assert!(shards.iter().any(|shard| shard.shard == "Master" && matches!(&shard.result, Outcome::Failure { error } if error.code == ErrorCode::Protocol)));
    assert!(shards.iter().any(|shard| shard.shard == "Caves"
        && matches!(
            shard.result,
            Outcome::Success {
                value: Value::Bool(true)
            }
        )));
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn repeated_announcements_complete_and_shutdown_cancels_future_notices() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let notices = temp.path().join("cluster/announcements");
    let announce = |count| Request::Announce {
        message: "notice".into(),
        count,
        interval: 0.05,
    };
    assert_eq!(invoke(&room, announce(3)).await.unwrap(), true);
    let delivered = fs::read_to_string(&notices).unwrap();
    assert_eq!(delivered.lines().count(), 3);
    for line in delivered.lines() {
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(line).unwrap()["count"],
            1
        );
    }
    let copy = room.clone();
    let pending = tokio::spawn(async move { invoke(&copy, announce(100)).await });
    until(&room, || {
        fs::read_to_string(&notices).unwrap().lines().count() > 3
    })
    .await;
    room.shutdown_priority().await.unwrap();
    assert_eq!(pending.await.unwrap().unwrap_err().code, ErrorCode::Unknown);
    let delivered = fs::read_to_string(&notices).unwrap();
    sleep(Duration::from_millis(100)).await;
    assert_eq!(fs::read_to_string(&notices).unwrap(), delivered);
    assert!(delivered.lines().count() < 103);
}

#[tokio::test]
async fn failed_stop_notice_still_saves_and_reaps_every_shard() {
    for response in [
        json!({"ok":false,"error":"lua_error"}),
        json!({"ok":true,"data":false}),
    ] {
        let (temp, room) = room().await;
        invoke(&room, Request::Start {}).await.unwrap();
        let root = temp.path().join("cluster");
        fs::write(root.join("announce-response.json"), response.to_string()).unwrap();
        let notice =
            serde_json::from_value(json!({"template":"stop {remaining}","delay":0.05})).unwrap();
        invoke(
            &room,
            Request::Stop {
                notice: Some(notice),
            },
        )
        .await
        .unwrap();
        assert!(!room.requires_container_restart());
        for name in ["Master", "Caves"] {
            assert_eq!(
                fs::read_to_string(root.join(name).join("native-lifecycle")).unwrap(),
                "start\nshutdown\nshutdown_save\n"
            );
        }
        assert_eq!(
            fs::read_to_string(root.join("announcements"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn stop_countdown_renders_parameters_and_shutdown_cancels_later_notices() {
    for delay in [0.0, 60.0] {
        let (temp, room) = room().await;
        invoke(&room, Request::Start {}).await.unwrap();
        let notices = temp.path().join("cluster/announcements");
        let notice = Countdown {
            template: "{{room}} {when} {remaining} {minutes} {why}".into(),
            delay,
            interval: 30.0,
            parameters: [("why".into(), CountdownParameter::Text("更新".into()))].into(),
        };
        let copy = room.clone();
        let stopping = tokio::spawn(async move {
            invoke(
                &copy,
                Request::Stop {
                    notice: Some(notice),
                },
            )
            .await
        });
        until(&room, || notices.exists()).await;
        if delay > 0.0 {
            room.shutdown_priority().await.unwrap();
            assert_eq!(
                stopping.await.unwrap().unwrap_err().code,
                ErrorCode::Unknown
            );
        } else {
            stopping.await.unwrap().unwrap();
        }
        let delivered = fs::read_to_string(notices).unwrap();
        let messages: Vec<serde_json::Value> = delivered
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["count"], 1);
        assert_eq!(
            messages[0]["message"],
            if delay == 0.0 {
                "{room} 即将 0 0 更新"
            } else {
                "{room} 将在约 1 分钟后 60 1 更新"
            }
        );
        assert!(
            room.driver_states().values().all(|state| !state.running
                && state.exit.as_ref().is_some_and(|exit| exit.output_drained))
        );
    }
}

#[tokio::test]
async fn migration_returns_native_acceptance_before_destination_entry() {
    let (temp, room) = room_with_shards(&[
        ("Master", 1, 19100),
        ("Caves", 2, 19200),
        ("Caves2", 3, 19300),
    ])
    .await;
    let root = temp.path().join("cluster");
    invoke(&room, Request::Start {}).await.unwrap();
    let migrate = |shard_id: &str| Request::Migrate {
        userid: "KU_ABC".into(),
        shard_id: shard_id.into(),
        portal_id: 1,
    };
    assert_eq!(
        invoke(&room, migrate("absent")).await.unwrap_err().code,
        ErrorCode::Invalid
    );
    assert!(!root.join("migration-requests").exists());
    fs::write(root.join("refuse-migration"), "").unwrap();
    let rejected = timeout(Duration::from_secs(1), invoke(&room, migrate("2")))
        .await
        .expect("native refusal must complete without waiting for migration")
        .unwrap();
    assert_eq!(rejected, false);
    assert!(room.status().operations.current.is_none());
    fs::remove_file(root.join("refuse-migration")).unwrap();
    for (id, destination) in [("2", "Caves"), ("3", "Caves2")] {
        fs::write(root.join("hold-migration"), "").unwrap();
        assert_eq!(
            timeout(Duration::from_secs(1), invoke(&room, migrate(id)))
                .await
                .expect("migration returns before arrival")
                .unwrap(),
            true
        );
        assert!(root.join("migration.json").exists());
        fs::remove_file(root.join("hold-migration")).unwrap();
        timeout(Duration::from_secs(3), async {
            loop {
                let located = invoke(
                    &room,
                    Request::GetPlayer {
                        userid: "KU_ABC".into(),
                    },
                )
                .await
                .unwrap();
                if located["state"] == "active" && located["shard"] == destination {
                    assert_eq!(
                        located["identity"]["session_id"],
                        format!("S_{destination}")
                    );
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(!root.join("migration.json").exists());
    }
    assert_eq!(
        fs::read_to_string(root.join("migration-requests")).unwrap(),
        "Master\nMaster\nCaves\n"
    );
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn stopped_permission_edits_preserve_native_records_without_starting_games() {
    let (temp, room) = room().await;
    let root = temp.path().join("cluster");
    let existing = b"KU_existing\xba\xba1790989763\xba\xbaRoom \xff\xba\n";
    fs::write(root.join("blocklist.txt"), existing).unwrap();
    assert_eq!(
        invoke(
            &room,
            Request::Ban {
                userid: "KU_new".into(),
                seconds: None
            }
        )
        .await
        .unwrap(),
        serde_json::Value::Null
    );
    assert_eq!(
        fs::read(root.join("blocklist.txt")).unwrap(),
        [existing.as_slice(), b"KU_new\n"].concat()
    );
    assert_eq!(
        invoke(&room, Request::Blocklist {}).await.unwrap(),
        json!(["KU_existing", "KU_new"])
    );
    for (userid, blocked) in [
        ("KU_existing", true),
        ("KU_new", true),
        ("KU_absent", false),
    ] {
        assert_eq!(
            invoke(
                &room,
                Request::IsBlocked {
                    userid: userid.into()
                }
            )
            .await
            .unwrap(),
            blocked
        );
    }
    for expected in [serde_json::Value::Null, serde_json::Value::Null] {
        assert_eq!(
            invoke(
                &room,
                Request::Unban {
                    userid: "KU_new".into()
                }
            )
            .await
            .unwrap(),
            expected
        );
    }
    assert_eq!(fs::read(root.join("blocklist.txt")).unwrap(), existing);
    assert_eq!(
        invoke(
            &room,
            Request::IsBlocked {
                userid: "KU_new".into()
            }
        )
        .await
        .unwrap(),
        false
    );
    let timed = invoke(
        &room,
        Request::Ban {
            userid: "KU_timed".into(),
            seconds: Some(60),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(timed.code, ErrorCode::NotReady);
    assert_eq!(fs::read(root.join("blocklist.txt")).unwrap(), existing);
    for request in [
        Request::Whitelist {
            userid: "KU_guest".into(),
        },
        Request::Unwhitelist {
            userid: "KU_guest".into(),
        },
    ] {
        assert_eq!(
            invoke(&room, request).await.unwrap(),
            serde_json::Value::Null
        );
    }
    assert!(fs::read(root.join("whitelist.txt")).unwrap().is_empty());
    assert_eq!(room.status().phase, Phase::Stopped);
}

#[tokio::test]
async fn native_optionals_and_permissions_use_the_master_authority() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    assert!(
        Envelope::new(
            Target::Shard("Caves".into()),
            Request::Ban {
                userid: "KU_ABC".into(),
                seconds: None
            }
        )
        .is_err()
    );
    let banned = invoke(
        &room,
        Request::Ban {
            userid: "KU_ABC".into(),
            seconds: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(banned, serde_json::Value::Null);
    assert_eq!(
        fs::read_to_string(temp.path().join("cluster/banned")).unwrap(),
        "Master:KU_ABC"
    );
    assert_eq!(
        invoke(&room, Request::Blocklist {}).await.unwrap(),
        json!(["KU_ABC"])
    );
    assert_eq!(
        invoke(
            &room,
            Request::Unban {
                userid: "KU_ABC".into()
            }
        )
        .await
        .unwrap(),
        serde_json::Value::Null
    );
    let changed = invoke(
        &room,
        Request::SetVitals {
            userid: "KU_ABC".into(),
            health: Some(0.5),
            hunger: None,
            sanity: None,
            temperature: None,
            moisture: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(changed, true);
    let vitals: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(temp.path().join("cluster/vitals")).unwrap())
            .unwrap();
    assert_eq!(vitals["health"], 0.5);
    assert!(!vitals.as_object().unwrap().contains_key("hunger"));
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_item_counts_and_permission_edits_reject_boolean_replies() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let respond = |request: &Request, data: Value| {
        fs::write(
            temp.path()
                .join(format!("cluster/Master/{}-response.json", request.method())),
            json!({"ok":true,"data":data}).to_string(),
        )
        .unwrap();
        room.invoke(Envelope::new(Target::Room, request.clone()).unwrap())
    };
    let give = Request::Give {
        userid: "KU_ABC".into(),
        item: "twigs".into(),
        count: 3,
    };
    let whitelist = Request::Whitelist {
        userid: "KU_ABC".into(),
    };
    assert!(matches!(
        respond(&give, json!(2)).await.unwrap(),
        RoomReply::Count(2)
    ));
    assert!(matches!(
        respond(&whitelist, Value::Null).await.unwrap(),
        RoomReply::Done
    ));
    for request in [give, whitelist] {
        assert_eq!(
            respond(&request, json!(true)).await.unwrap_err().code,
            ErrorCode::Protocol
        );
    }
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn despawn_requires_a_valid_player_observation_before_dispatch() {
    let (temp, room) = room().await;
    let root = temp.path().join("cluster");
    invoke(&room, Request::Start {}).await.unwrap();
    let lookup = root.join("Master/locate_player-response.json");
    let respond = |data: &Value| {
        fs::write(&lookup, json!({"ok":true, "data":data}).to_string()).unwrap();
    };
    let observation = json!({
        "session_id":"S_Master", "present":true, "departing":false, "loaded":null, "guid":17,
        "player":{"userid":"KU_ABC","custom":[true,null]}
    });
    respond(&observation);
    let userid = "KU_ABC".to_owned();
    let player = invoke(&room, Request::GetPlayer { userid }).await.unwrap();
    assert_eq!(player["state"], "active");
    assert_eq!(player["player"], observation["player"]);

    for details in [Value::Null, json!({}), json!({"userid":"KU_OTHER"})] {
        let mut malformed = observation.clone();
        malformed["player"] = details;
        respond(&malformed);
        let userid = "KU_ABC".to_owned();
        let error = invoke(&room, Request::GetPlayer { userid })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Protocol, "{malformed}");
    }

    let mut invalid = vec![json!(["S_Master", true, false, null, 17])];
    for field in ["session_id", "present", "departing", "loaded", "guid"] {
        let mut missing = observation.clone();
        missing.as_object_mut().unwrap().remove(field);
        invalid.push(missing);
    }
    for (field, value) in [
        ("session_id", json!("")),
        ("present", json!(1)),
        ("present", json!(false)),
        ("departing", json!("false")),
        ("loaded", json!("false")),
        ("guid", json!("17")),
        ("guid", json!(0)),
        (
            "guid",
            json!(dst_server::runtime::model::MAX_SAFE_INTEGER + 1),
        ),
    ] {
        let mut malformed = observation.clone();
        malformed[field] = value;
        invalid.push(malformed);
    }
    for (field, value) in [
        ("loaded", json!(true)),
        ("loaded", json!(false)),
        ("departing", json!(true)),
        ("present", json!(false)),
    ] {
        let mut malformed = observation.clone();
        malformed["guid"] = Value::Null;
        malformed[field] = value;
        invalid.push(malformed);
    }
    for data in invalid {
        respond(&data);
        let userid = "KU_ABC".to_owned();
        let error = invoke(&room, Request::Despawn { userid })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Protocol, "{data}");
        assert_eq!(error.details()["command"], "locate_player");
        assert!(!root.join("player-loading").exists());
    }
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn despawn_distinguishes_failed_routing_from_failed_confirmation() {
    let (temp, room) = room().await;
    let root = temp.path().join("cluster");
    invoke(&room, Request::Start {}).await.unwrap();
    let despawn = || Request::Despawn {
        userid: "KU_ABC".into(),
    };
    let lookup = root.join("Caves/locate_player-response.json");
    let failed_lookup = r#"{"ok":false,"error":"lua_error"}"#;
    fs::write(&lookup, failed_lookup).unwrap();
    let error = invoke(&room, despawn()).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Lua);
    assert!(!root.join("player-loading").exists());
    fs::remove_file(&lookup).unwrap();

    fs::write(root.join("Master/reload-during-locate_player"), "").unwrap();
    let error = invoke(&room, despawn()).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::StaleReference);
    assert_eq!(error.details()["command"], "locate_player");
    assert!(error.details()["cause"]["request_id"].is_string());
    assert!(error.details()["accepted"].is_null());
    assert!(!root.join("player-loading").exists());
    until(&room, || room.driver_states()["Master"].ready).await;
    room.refresh_health().await.unwrap();

    let hold = root.join("Master/hold-despawn");
    let waiting = root.join("Master/despawn-waiting");
    let master_lookup = root.join("Master/locate_player-response.json");
    let confirmation = |guid: Value, loaded: Value| {
        json!({"ok":true, "data":{
            "session_id":"S_Master", "present":true, "departing":false,
            "guid":guid, "loaded":loaded
        }})
        .to_string()
    };
    for (path, response, cause) in [
        (&lookup, failed_lookup.to_owned(), "lua"),
        (
            &master_lookup,
            confirmation(json!("17"), json!(true)),
            "protocol",
        ),
        (
            &master_lookup,
            confirmation(json!(null), json!("false")),
            "protocol",
        ),
        (
            &master_lookup,
            confirmation(json!(null), json!(true)),
            "protocol",
        ),
    ] {
        fs::write(&hold, "").unwrap();
        let request = {
            let room = room.clone();
            tokio::spawn(async move { invoke(&room, despawn()).await })
        };
        until(&room, || waiting.exists()).await;
        fs::write(path, response).unwrap();
        fs::remove_file(&hold).unwrap();
        let error = request.await.unwrap().unwrap_err();
        assert!(root.join("player-loading").exists());
        assert_eq!(error.code, ErrorCode::Unknown);
        assert_eq!(error.details()["cause"]["code"], cause);
        assert_eq!(error.details()["shard"], "Master");
        fs::remove_file(path).unwrap();
        fs::remove_file(&waiting).unwrap();
        fs::remove_file(root.join("player-loading")).unwrap();
    }

    let reply = root.join("Master/despawn-response.json");
    fs::write(&reply, r#"{"ok":true,"data":"true"}"#).unwrap();
    let error = invoke(&room, despawn()).await.unwrap_err();
    assert!(root.join("player-loading").exists());
    assert_eq!(error.code, ErrorCode::Unknown);
    assert_eq!(error.details()["cause"]["code"], "protocol");

    fs::remove_file(root.join("player-loading")).unwrap();
    fs::write(&reply, r#"{"ok":true,"data":false}"#).unwrap();
    assert_eq!(invoke(&room, despawn()).await.unwrap(), false);
    fs::remove_file(reply).unwrap();
    fs::remove_file(root.join("player-loading")).unwrap();
    assert_eq!(invoke(&room, despawn()).await.unwrap(), true);
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn kick_handles_loading_and_migrating_connections_and_reports_partial_failures() {
    for (scenario, state, shard) in [
        ("lobby", "loading", None),
        ("handshake", "loading", Some("Caves")),
        ("migrating", "departing", Some("Master")),
        ("leaving", "departing", Some("Master")),
        ("partial", "active", Some("Master")),
    ] {
        let (temp, room) = room().await;
        let root = temp.path().join("cluster");
        invoke(&room, Request::Start {}).await.unwrap();
        if scenario == "lobby" {
            // Both shards list the lobby client before either has a character.
            fs::write(root.join("player-loading"), "").unwrap();
            fs::write(root.join("player-handshake"), "").unwrap();
        } else if scenario == "handshake" {
            fs::write(root.join("player-location"), "Caves").unwrap();
            fs::write(root.join("player-handshake"), "").unwrap();
        } else if scenario == "migrating" {
            fs::write(root.join("hold-migration"), "").unwrap();
            invoke(
                &room,
                Request::Migrate {
                    userid: "KU_ABC".into(),
                    shard_id: "2".into(),
                    portal_id: 1,
                },
            )
            .await
            .unwrap();
        } else if scenario == "leaving" {
            fs::write(root.join("player-departing"), "").unwrap();
        } else {
            fs::write(root.join("invalid-kick-Caves"), "").unwrap();
        }
        let player = invoke(
            &room,
            Request::GetPlayer {
                userid: "KU_ABC".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(player["state"], state);
        assert_eq!(player["shard"].as_str(), shard);
        assert_eq!(player["identity"].is_null(), shard.is_none());
        assert_eq!(player["player"]["userid"], "KU_ABC");
        if state != "active" {
            let error = invoke(
                &room,
                Request::Inventory {
                    userid: "KU_ABC".into(),
                },
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::NotReady);
            assert_eq!(error.details()["state"], state);
        }
        let result = invoke(
            &room,
            Request::Kick {
                userid: "KU_ABC".into(),
            },
        )
        .await;
        if scenario == "partial" {
            assert_eq!(result.unwrap_err().code, ErrorCode::PartialFailure);
        } else {
            assert_eq!(result.unwrap(), true);
            assert_eq!(
                invoke(
                    &room,
                    Request::Kick {
                        userid: "KU_ABC".into()
                    }
                )
                .await
                .unwrap(),
                false
            );
        }
        let requests = fs::read_to_string(root.join("kick-requests")).unwrap();
        assert!(requests.contains("Master") && requests.contains("Caves"));
        room.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn vote_control_routes_to_master_and_preserves_native_rejections() {
    let (temp, room) = room().await;
    let root = temp.path().join("cluster");
    invoke(&room, Request::Start {}).await.unwrap();
    let response = json!({"enabled": true, "current": null});
    fs::write(root.join("vote-response.json"), response.to_string()).unwrap();
    assert_eq!(invoke(&room, Request::GetVote {}).await.unwrap(), response);
    assert!(root.join("Master.vote-call").exists() && !root.join("Caves.vote-call").exists());
    fs::write(
        root.join("vote-response.json"),
        r#"{"error":{"code":"busy","message":"active vote"}}"#,
    )
    .unwrap();
    let start = || Request::StartVote {
        command: "kick".into(),
        starter_userid: "KU_A".into(),
        target_userid: Some("KU_B".into()),
    };
    let error = invoke(&room, start()).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Busy);
    let forwarded: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("Master.vote-call")).unwrap()).unwrap();
    assert_eq!(
        forwarded["arguments"],
        json!({"command":"kick", "starter_userid":"KU_A", "target_userid":"KU_B"})
    );
    fs::write(root.join("player-location"), "Caves").unwrap();
    fs::write(
        root.join("vote-access.json"),
        r#"{"error":{"code":"invalid","message":"starter cannot access this command"}}"#,
    )
    .unwrap();
    assert_eq!(
        invoke(&room, start()).await.unwrap_err().code,
        ErrorCode::Invalid
    );
    let access: Value =
        serde_json::from_slice(&fs::read(root.join("Caves.vote-access")).unwrap()).unwrap();
    assert_eq!(access["userid"], "KU_A");
    assert_eq!(access["_expected_session_id"], "S_Caves");
    assert_eq!(access["_expected_generation"], 1);
    assert!(access["_expected_guid"].as_u64().is_some());
    fs::write(root.join("vote-access.json"), "42").unwrap();
    let vote = json!({"enabled":true,"current":{"command":"kick","starter_userid":"KU_A","target_userid":"KU_B"}});
    fs::write(root.join("vote-response.json"), vote.to_string()).unwrap();
    assert_eq!(invoke(&room, start()).await.unwrap(), vote);
    let forwarded: Value =
        serde_json::from_slice(&fs::read(root.join("Master.vote-call")).unwrap()).unwrap();
    assert_eq!(forwarded["arguments"]["_checked_command_hash"], 42);
    assert!(!root.join("Caves.vote-call").exists());
    fs::write(root.join("vote-response.json"), "true").unwrap();
    assert_eq!(invoke(&room, Request::CancelVote {}).await.unwrap(), true);
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn configuration_field_edits_validate_all_changes_before_writing() {
    let (temp, room) = room().await;
    let reply = room
        .invoke(Envelope::new(Target::Room, Request::ReadConfiguration {}).unwrap())
        .await
        .unwrap();
    assert!(!format!("{reply:?}").contains("test-room-key"));
    let before = reply.into_value().unwrap();
    assert_eq!(before["cluster"]["settings"]["cluster_key"], "**********");
    let invalid = invoke(
        &room,
        Request::EditConfiguration {
            changes: vec![
                (
                    "/cluster/settings/cluster_name".into(),
                    json!("must not be written"),
                ),
                ("/policy/timezone".into(), json!("invalid")),
            ],
            unset: vec![],
        },
    )
    .await;
    assert!(invalid.is_err());
    assert_eq!(
        invoke(&room, Request::ReadConfiguration {}).await.unwrap(),
        before
    );
    let permission = temp.path().join("cluster/blocklist.txt");
    fs::write(&permission, b"KU_banned\xba\xff\n").unwrap();
    invoke(
        &room,
        Request::EditConfiguration {
            changes: vec![
                ("/cluster/settings/cluster_name".into(), json!("renamed")),
                ("/policy/mod_auto_update".into(), json!(false)),
            ],
            unset: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(fs::read(&permission).unwrap(), b"KU_banned\xba\xff\n");
    invoke(&room, Request::Start {}).await.unwrap();
    invoke(
        &room,
        Request::EditConfiguration {
            changes: vec![("/policy/timezone".into(), json!("UTC"))],
            unset: vec![],
        },
    )
    .await
    .unwrap();
    let error = invoke(
        &room,
        Request::EditConfiguration {
            changes: vec![("/policy".into(), json!([]))],
            unset: vec![],
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::Invalid);
    assert_eq!(error.details()["field"], "policy");
    assert!(
        invoke(
            &room,
            Request::EditConfiguration {
                changes: vec![("/cluster/settings/max_players".into(), json!(12))],
                unset: vec![],
            }
        )
        .await
        .is_err()
    );
    let saved = invoke(&room, Request::ReadConfiguration {}).await.unwrap();
    assert_eq!(saved["cluster"]["settings"]["cluster_name"], "renamed");
    assert_eq!(saved["policy"]["timezone"], "UTC");
    assert_eq!(saved["policy"]["mod_auto_update"], false);
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn configuration_cannot_change_published_query_ports() {
    let (temp, room) = room().await;
    room.set_external_ports([("Master".into(), 29100), ("Caves".into(), 29200)].into())
        .unwrap();
    let path = temp.path().join("cluster/Master/server.ini");
    let before = fs::read(&path).unwrap();
    let mut configuration = ClusterConfig::from_dir(temp.path().join("cluster")).unwrap();
    let master = configuration.shards.get_mut("Master").unwrap();
    master.settings.master_server_port = Some(19102);
    let error = invoke(
        &room,
        Request::Configure {
            configuration: Box::new(configuration),
            replace_permissions: false,
        },
    )
    .await
    .unwrap_err();
    assert!(error.message.contains("published"), "{error}");
    assert_eq!(fs::read(path).unwrap(), before);
}

#[tokio::test]
async fn admin_changes_preserve_native_lists_and_reload_every_shard() {
    let (temp, room) = room().await;
    let root = temp.path().join("cluster");
    let banned = b"KU_banned\xba\xba1790989763\xba\xbaRoom \xff\xba\n";
    fs::write(root.join("blocklist.txt"), banned).unwrap();
    fs::write(root.join("whitelist.txt"), b"KU_guest\n").unwrap();
    let RoomReply::Configuration(configuration) = room
        .invoke(Envelope::new(Target::Room, Request::ReadConfiguration {}).unwrap())
        .await
        .unwrap()
    else {
        panic!("expected configuration")
    };
    assert_eq!(configuration.cluster.to_value()["blocklist"], "KU_banned\n");
    assert_eq!(
        invoke(
            &room,
            Request::SetAdmin {
                userid: "KU_first".into(),
                enabled: true
            }
        )
        .await
        .unwrap(),
        serde_json::Value::Null
    );
    assert!(!root.join("Master.permissions").exists());
    invoke(&room, Request::Start {}).await.unwrap();
    fs::create_dir_all(root.join("mods")).unwrap();
    fs::write(
        root.join("mods/dedicated_server_mods_setup.lua"),
        "local id = '123'; ServerModSetup(id)",
    )
    .unwrap();
    assert_eq!(
        invoke(
            &room,
            Request::SetAdmin {
                userid: "KU_second".into(),
                enabled: true
            }
        )
        .await
        .unwrap(),
        serde_json::Value::Null
    );
    for shard in ["Master", "Caves"] {
        assert_eq!(
            fs::read(root.join(format!("{shard}.permissions"))).unwrap(),
            b"KU_first\nKU_second\n"
        );
    }
    assert_eq!(
        invoke(&room, Request::ReadPermissions {}).await.unwrap(),
        json!({"adminlist":["KU_first","KU_second"],"blocklist":["KU_banned"],"whitelist":["KU_guest"]})
    );
    assert_eq!(
        invoke(
            &room,
            Request::IsAdmin {
                userid: "KU_second".into()
            }
        )
        .await
        .unwrap(),
        true
    );
    fs::write(root.join("refuse-permissions-Caves"), "").unwrap();
    let failed = invoke(
        &room,
        Request::SetAdmin {
            userid: "KU_second".into(),
            enabled: false,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(failed.code, ErrorCode::PartialFailure);
    assert_eq!(failed.details()["adminlist"], json!(["KU_first"]));
    assert_eq!(
        invoke(
            &room,
            Request::IsAdmin {
                userid: "KU_second".into()
            }
        )
        .await
        .unwrap(),
        false
    );
    assert_eq!(fs::read(root.join("blocklist.txt")).unwrap(), banned);
    assert_eq!(fs::read(root.join("whitelist.txt")).unwrap(), b"KU_guest\n");
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn room_owns_cancelled_mutation_and_reaps_all_shards() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    assert_eq!(room.status().phase, Phase::Running);
    assert!(
        room.status()
            .shards
            .iter()
            .all(|shard| shard.readiness.ready())
    );
    let identities: std::collections::BTreeSet<_> = room
        .status()
        .shards
        .iter()
        .map(|shard| shard.identity.as_ref().unwrap().process_id.clone())
        .collect();
    assert_eq!(
        identities.len(),
        2,
        "shared launch options must retain distinct process identities"
    );
    for id in &identities {
        assert_eq!(id.parse::<ulid::Ulid>().unwrap().to_string(), *id);
    }
    let pids: Vec<_> = room
        .driver_states()
        .values()
        .map(|state| state.pid)
        .collect();
    assert!(RoomLock::try_acquire(temp.path().join("cluster")).is_err());
    let hold = temp.path().join("cluster/Master/hold-evaluate");
    fs::write(&hold, "").unwrap();
    let mut slow = Envelope::new(
        Target::Shard("Master".into()),
        Request::Execute {
            source: "slow".into(),
        },
    )
    .unwrap();
    slow.timeout = Some(0.05);
    assert_eq!(
        room.invoke(slow).await.unwrap_err().code,
        ErrorCode::Timeout
    );
    assert_eq!(
        invoke(&room, Request::Save {}).await.unwrap_err().code,
        ErrorCode::Busy
    );
    assert_eq!(
        invoke(&room, Request::Status {}).await.unwrap()["phase"],
        "running"
    );
    fs::remove_file(&hold).unwrap();
    until(&room, || room.status().operations.current.is_none()).await;
    assert_eq!(
        fs::read_to_string(temp.path().join("cluster/executions")).unwrap(),
        "1"
    );
    let completed = room.status().operations.last.unwrap();
    assert!(completed.completed_at_ns.is_some());
    assert_eq!(completed.error, None);
    let saved = invoke(&room, Request::Save {}).await.unwrap();
    assert_eq!(saved, true);
    let moved = invoke(
        &room,
        Request::Teleport {
            userid: "KU_ABC".into(),
            x: 1.0,
            y: 0.0,
            z: 2.0,
        },
    )
    .await
    .unwrap();
    assert_eq!(moved, json!(true));
    assert_eq!(
        invoke(
            &room,
            Request::Kick {
                userid: "KU_ABC".into()
            }
        )
        .await
        .unwrap(),
        true
    );
    assert_eq!(
        invoke(
            &room,
            Request::GetPlayer {
                userid: "KU_ABC".into()
            }
        )
        .await
        .unwrap()["state"],
        "disconnected"
    );
    let stopped: StopResult =
        serde_json::from_value(invoke(&room, Request::Stop { notice: None }).await.unwrap())
            .unwrap();
    assert!(stopped.shards.iter().all(|shard|matches!(&shard.result,Outcome::Success{value} if !value.forced && value.output_drained)));
    for pid in pids {
        assert_eq!(unsafe { libc::kill(pid as i32, 0) }, -1);
    }
    assert_eq!(room.status().phase, Phase::Stopped);
    assert!(!room.requires_container_restart());
    drop(room);
    timeout(Duration::from_secs(2), async {
        loop {
            if RoomLock::try_acquire(temp.path().join("cluster")).is_ok() {
                break;
            }
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn save_returns_on_acceptance_and_unexpected_shard_exit_stops_the_room() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    fs::write(temp.path().join("cluster/hold-save"), "").unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), invoke(&room, Request::Save {}))
            .await
            .expect("save returns before persistence")
            .unwrap(),
        true
    );
    for name in ["Master", "Caves"] {
        let RoomReply::Native(runtime) = room
            .invoke(Envelope::new(Target::Shard(name.into()), Request::Runtime {}).unwrap())
            .await
            .unwrap()
        else {
            panic!("expected a native runtime");
        };
        assert_eq!(runtime["snapshot"], 5);
    }
    let crash = Envelope::new(
        Target::Shard("Master".into()),
        Request::Execute {
            source: "crash".into(),
        },
    )
    .unwrap();
    assert!(room.invoke(crash).await.is_err());
    until(&room, || {
        room.status().phase == Phase::Failed
            && room.driver_states().values().all(|state| {
                !state.running && state.exit.as_ref().is_some_and(|exit| exit.output_drained)
            })
    })
    .await;
    assert!(room.requires_container_restart());
    let states: Vec<_> = room.driver_states().into_values().collect();
    assert!(states.iter().all(|state| state.failure.is_none()));
    assert!(matches!(
        room.last_failure().unwrap().classification,
        dst_server::runtime::Failure::Retryable
    ));
    assert_eq!(
        invoke(&room, Request::Start {}).await.unwrap_err().code,
        ErrorCode::NotReady
    );
}

#[tokio::test]
async fn stopped_guard_excludes_start_and_cancelled_kill_keeps_cleanup_owned() {
    let (_temp, room) = room().await;
    let guard = room.while_stopped().await.unwrap();
    assert_eq!(
        invoke(&room, Request::Start {}).await.unwrap_err().code,
        ErrorCode::Busy
    );
    drop(guard);
    invoke(&room, Request::Start {}).await.unwrap();
    assert_eq!(
        room.while_stopped().await.err().unwrap().code,
        ErrorCode::Busy
    );
    let slow = Envelope::new(
        Target::Shard("Master".into()),
        Request::Execute {
            source: "slow".into(),
        },
    )
    .unwrap();
    let copy = room.clone();
    let request = tokio::spawn(async move { copy.invoke(slow).await });
    until(&room, || room.status().operations.current.is_some()).await;
    let mut kill = Envelope::new(Target::Room, Request::Kill {}).unwrap();
    kill.timeout = Some(0.000_001);
    let _ = room.invoke(kill).await;
    let _ = request.await;
    until(&room, || {
        room.status().operations.current.is_none()
            && room.driver_states().values().all(|state| {
                !state.running && state.exit.as_ref().is_some_and(|exit| exit.output_drained)
            })
    })
    .await;
    assert!(room.requires_container_restart());
}

#[tokio::test]
async fn rollback_rejects_positional_catalogs_and_snapshot_entries_before_dispatch() {
    let (temp, room) = room().await;
    let root = temp.path().join("cluster");
    invoke(&room, Request::Start {}).await.unwrap();
    let file = "session/S_Master/0000000004";
    let latest = json!({"snapshot_id":4,"world_file":file});
    let prior = json!({"snapshot_id":3,"world_file":"session/S_Master/0000000003"});
    for data in [
        json!(["S_Master", [latest], false]),
        json!({"session_id":"S_Master","snapshots":[[4,file]],"has_more":false}),
        json!({"session_id":"S_Master","snapshots":[{"snapshot_id":4},prior],"has_more":false}),
        json!({"session_id":"S_Master","snapshots":[latest,latest],"has_more":false}),
        json!({"session_id":"S_Master","snapshots":[prior,latest],"has_more":false}),
        json!({"session_id":"S_Master","snapshots":[],"has_more":true}),
    ] {
        fs::write(
            root.join("Master/list_snapshots-response.json"),
            json!({"ok":true,"data":data}).to_string(),
        )
        .unwrap();
        let error = invoke(&room, Request::Reset {}).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Protocol, "{data}");
        assert!(!root.join("reload-request").exists());
    }
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn rollback_uses_clock_metadata_only_to_match_days() {
    let (temp, room) = room().await;
    let meta = |shard: &str, id: u64| {
        temp.path().join(format!(
            "cluster/{shard}/save/session/S_{shard}/{id:010}.meta"
        ))
    };
    fs::write(meta("Master", 1), "broken").unwrap();
    fs::copy(meta("Master", 3), meta("Master", 2)).unwrap();
    fs::write(meta("Caves", 2), "broken").unwrap();
    fs::remove_file(meta("Master", 4)).unwrap();
    fs::write(meta("Caves", 4), "broken").unwrap();
    invoke(&room, Request::Start {}).await.unwrap();

    let catalog = invoke(
        &room,
        Request::Snapshots {
            limit: 4,
            before: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        catalog["snapshots"][0],
        json!({"snapshot_id":4, "world_file":"save/session/S_Master/0000000004", "metadata":null})
    );
    assert_eq!(
        catalog["snapshots"][1],
        json!({
            "snapshot_id":3, "world_file":"save/session/S_Master/0000000003",
            "metadata":{"clock":{"cycles":2}, "day":3}
        })
    );
    assert_eq!(catalog["snapshots"][3]["metadata"], Value::Null);
    let reset = invoke(&room, Request::Reset {}).await.unwrap();
    assert_eq!(reset, catalog["snapshots"][0]);
    let explicit = invoke(
        &room,
        Request::RollbackToSnapshot {
            session_id: "S_Master".into(),
            snapshot_id: 4,
        },
    )
    .await
    .unwrap();
    assert!(explicit.is_null());
    let selected = invoke(&room, Request::Rollback { count: 1 }).await.unwrap();
    assert_eq!(selected, catalog["snapshots"][1]);

    let day = invoke(&room, Request::RollbackToDay { day: 3 })
        .await
        .unwrap();
    assert_eq!(day, catalog["snapshots"][1]);
    fs::copy(meta("Caves", 3), meta("Caves", 2)).unwrap();
    let day = invoke(&room, Request::RollbackToDay { day: 3 })
        .await
        .unwrap();
    assert_eq!(day["snapshot_id"], 2);
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn reload_confirms_every_generation_session_and_selected_snapshot() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let before = room.driver_states();
    let error = invoke(
        &room,
        Request::RollbackToSnapshot {
            session_id: "S_Caves".into(),
            snapshot_id: 4,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::StaleReference);
    let cave_world = temp
        .path()
        .join("cluster/Caves/save/session/S_Caves/0000000004");
    fs::write(&cave_world, []).unwrap();
    fs::remove_file(cave_world.with_extension("meta")).unwrap();
    let error = invoke(
        &room,
        Request::RollbackToSnapshot {
            session_id: "S_Master".into(),
            snapshot_id: 4,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
    fs::write(
        temp.path()
            .join("cluster/Master/save/session/S_Master/0000000004"),
        [],
    )
    .unwrap();
    let catalog = invoke(
        &room,
        Request::Snapshots {
            limit: 1,
            before: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(catalog["snapshots"][0]["snapshot_id"], 4);
    assert_eq!(catalog["snapshots"][0]["metadata"], Value::Null);
    assert_eq!(
        invoke(&room, Request::Reset {}).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    assert!(!temp.path().join("cluster/reload-request").exists());
    let selected = invoke(&room, Request::Rollback { count: 1 }).await.unwrap();
    assert_eq!(selected["snapshot_id"], 3);
    for (name, state) in room.driver_states() {
        assert_eq!(state.session_id, before[&name].session_id);
        assert_eq!(state.generation, Some(2));
        assert_eq!(state.runtime.unwrap().snapshot, 4);
    }
    let driver = temp.path().join("cluster/Caves/dst_server_driver.json");
    let original = fs::read(&driver).unwrap();
    let error = invoke(
        &room,
        Request::Regenerate {
            seeds: [("Caves".into(), 0), ("Unknown".into(), 123)].into(),
            expected_session_id: None,
            require_empty: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::Invalid);
    assert_eq!(fs::read(&driver).unwrap(), original);
    invoke(
        &room,
        Request::Regenerate {
            seeds: [("Caves".into(), 0)].into(),
            expected_session_id: before["Master"].session_id.clone(),
            require_empty: Some(true),
        },
    )
    .await
    .unwrap();
    for (name, state) in room.driver_states() {
        assert_ne!(state.session_id, before[&name].session_id);
        assert_eq!(state.generation, Some(3));
        assert_eq!(state.runtime.unwrap().seed, (name == "Caves").then_some(0));
    }
    assert_eq!(fs::read(driver).unwrap(), original);
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn progress_commands_recheck_every_shard_after_their_last_query() {
    for (query, request, marker) in [
        (
            "list_snapshots",
            Request::RollbackToSnapshot {
                session_id: "S_Master".into(),
                snapshot_id: 4,
            },
            "reload-request",
        ),
        (
            "presence",
            Request::Regenerate {
                seeds: Default::default(),
                expected_session_id: None,
                require_empty: Some(true),
            },
            "reload-request",
        ),
        ("runtime", Request::Save {}, "save-request"),
    ] {
        let (temp, room) = room().await;
        let root = temp.path().join("cluster");
        invoke(&room, Request::Start {}).await.unwrap();
        let hold = root.join(format!("Master/hold-{query}"));
        fs::write(&hold, "").unwrap();
        let task = {
            let room = room.clone();
            tokio::spawn(async move { invoke(&room, request).await })
        };
        until(&room, || {
            root.join(format!("Master/{query}-waiting")).exists()
        })
        .await;
        fs::write(root.join("unhealthy"), "").unwrap();
        room.invoke(Envelope::new(Target::Shard("Caves".into()), Request::Health {}).unwrap())
            .await
            .unwrap();
        assert!(!room.driver_states()["Caves"].ready);
        fs::remove_file(hold).unwrap();
        assert_eq!(task.await.unwrap().unwrap_err().code, ErrorCode::NotReady);
        assert!(!root.join(marker).exists());
        room.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn failed_seed_preflight_does_not_dispatch_a_destructive_reset() {
    let (temp, room) = room_with_shards(&[("Master", 1, 19100)]).await;
    let cluster = temp.path().join("cluster");
    fs::write(
        cluster.join("Master/worldgenoverride.lua"),
        r#"return {override_enabled=true, worldgen_preset="SURVIVAL_TOGETHER",
            settings_preset="SURVIVAL_TOGETHER", overrides={world_size="small"}}"#,
    )
    .unwrap();
    invoke(&room, Request::Start {}).await.unwrap();
    // Exhausted attempts and failures during layout selection both prevent a reset.
    for seed in [4_319_701, 972_084_948, 547_664_888] {
        let error = invoke(
            &room,
            Request::Regenerate {
                seeds: [("Master".into(), seed)].into(),
                expected_session_id: None,
                require_empty: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Invalid);
        assert!(error.message.contains(&seed.to_string()));
        assert!(!cluster.join("reload-request").exists());
    }
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn regeneration_requires_valid_presence_from_every_shard() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let cluster = temp.path().join("cluster");
    fs::write(
        cluster.join("Caves/presence.json"),
        r#"{"idle_seconds":2,"observed_seconds":1}"#,
    )
    .unwrap();
    let error = invoke(
        &room,
        Request::Regenerate {
            seeds: Default::default(),
            expected_session_id: Some("S_Master".into()),
            require_empty: Some(true),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::Protocol);
    assert_eq!(error.details()["shards"], json!(["Caves"]));
    assert!(!cluster.join("reload-request").exists());
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn regeneration_reports_unknown_when_the_reloaded_shards_cannot_be_confirmed() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let cluster = temp.path().join("cluster");
    fs::write(cluster.join("Caves/connected-shards.json"), "[]").unwrap();
    let error = invoke(
        &room,
        Request::Regenerate {
            seeds: Default::default(),
            expected_session_id: Some("S_Master".into()),
            require_empty: Some(true),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::Unknown);
    assert_eq!(error.details()["cause"]["code"], "protocol");
    assert_eq!(
        error.details()["cause"]["details"]["shards"],
        json!(["Caves"])
    );
    assert_eq!(
        error.details()["cause"]["details"]["command"],
        "connected_shards"
    );
    let applied: Value =
        serde_json::from_slice(&fs::read(cluster.join("reload-request")).unwrap()).unwrap();
    assert_eq!(applied["id"], 1);
    let last = room.status().operations.last.unwrap();
    assert_eq!(last.method, "regenerate");
    assert_eq!(last.error, Some(ErrorCode::Unknown));
    assert_eq!(room.status().error, Some(error));
    let failure = room.last_failure().unwrap();
    assert_eq!(
        failure.trigger.stage,
        dst_server::runtime::FailureStage::Runtime
    );
    assert_eq!(failure.trigger.operation_id, Some(last.id));
    assert_eq!(failure.trigger.command.as_deref(), Some("connected_shards"));
    assert_eq!(failure.trigger.code, Some(ErrorCode::Protocol));
    assert!(failure.shards["Caves"].failed);
    assert!(!failure.shards["Master"].failed);
    assert!(failure.complete);
    assert!(
        failure
            .shards
            .values()
            .all(|shard| shard.exit.as_ref().unwrap().output_drained)
    );
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn health_checks_each_native_self_id_and_waits_for_its_ready_peers() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    for caves_method in ["connected_shards", "health"] {
        let checks =
            [("Master", "connected_shards"), ("Caves", caves_method)].map(|(name, method)| {
                let shard = temp.path().join("cluster").join(name);
                (
                    shard.join(format!("hold-{method}")),
                    shard.join(format!("{method}-waiting")),
                )
            });
        for (hold, _) in &checks {
            fs::write(hold, "").unwrap();
        }
        let probe = {
            let room = room.clone();
            tokio::spawn(async move { room.refresh_health().await })
        };
        until(&room, || checks.iter().all(|(_, waiting)| waiting.exists())).await;
        if caves_method == "health" {
            // Both replies still fit within the same five-second room check.
            tokio::time::pause();
            tokio::time::advance(Duration::from_millis(4100)).await;
            tokio::time::resume();
        }
        for (hold, waiting) in checks {
            fs::remove_file(hold).unwrap();
            fs::remove_file(waiting).unwrap();
        }
        probe.await.unwrap().unwrap();
    }

    let caves = temp.path().join("cluster/Caves");
    let runtime = caves.join("reload-during-runtime");
    fs::write(&runtime, "").unwrap();
    let response = caves.join("connected-shards.json");
    let current = json!({"id":"2","name":"Caves","is_current":true,"ready":true,"tags":["cave"]});
    let connected = json!([current, {"id":"1","is_current":false,"ready":true}]);
    fs::write(&response, connected.to_string()).unwrap();
    room.refresh_health().await.unwrap();
    let query = Envelope::new(Target::Shard("Caves".into()), Request::ConnectedShards {}).unwrap();
    assert!(
        matches!(room.invoke(query).await.unwrap(), RoomReply::Native(value) if value == connected)
    );
    let unready = || {
        room.status()
            .shards
            .into_iter()
            .filter(|shard| !shard.readiness.ready())
            .map(|shard| shard.name)
            .collect::<Vec<_>>()
    };
    for (peers, code) in [
        (
            json!([{"id":"2","name":"Caves","ready":true}]),
            ErrorCode::Protocol,
        ),
        (
            json!([current, ["1", "Master", false, true]]),
            ErrorCode::Protocol,
        ),
        (
            json!([current, {"id":"1","is_current":false,"ready":"yes"}]),
            ErrorCode::Protocol,
        ),
        (
            json!([current, {"id":"2","is_current":false,"ready":true}]),
            ErrorCode::Protocol,
        ),
        (
            json!([{"id":"1","name":"Caves","is_current":true,"ready":true}]),
            ErrorCode::Conflict,
        ),
        (
            json!([
                {"id":"3","name":"Caves","is_current":true,"ready":true},
                {"id":"1","is_current":false,"ready":true},
            ]),
            ErrorCode::Conflict,
        ),
    ] {
        fs::write(&response, serde_json::to_vec(&peers).unwrap()).unwrap();
        let error = room.refresh_health().await.unwrap_err();
        assert_eq!(error.code, code, "{peers}");
        assert_eq!(error.details()["command"], "connected_shards");
        assert_eq!(error.details()["shards"], json!(["Caves"]));
        assert_eq!(unready(), ["Caves"], "{peers}");
    }
    let peers = json!([
        {"id":"1","name":"Master","is_current":false,"ready":false},
        {"id":"2","name":"Caves","is_current":true,"ready":true},
    ]);
    fs::write(&response, serde_json::to_vec(&peers).unwrap()).unwrap();
    let error = room.refresh_health().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    assert_eq!(error.details()["command"], "connected_shards");
    assert_eq!(error.details()["shards"], json!(["Caves"]));
    assert!(!room.requires_container_restart());
    assert!(
        room.status()
            .shards
            .iter()
            .any(|shard| { shard.name == "Caves" && shard.readiness.missing_shards == ["Master"] })
    );

    // Swap the missing connection without ever making the entire room ready.
    let master = temp.path().join("cluster/Master/connected-shards.json");
    let peers = json!([
        {"id":"1","name":"Master","is_current":true,"ready":true},
        {"id":"2","name":"Caves","is_current":false,"ready":false},
    ]);
    fs::write(&master, peers.to_string()).unwrap();
    fs::remove_file(response).unwrap();
    let mut updates = room.watch();
    let check = {
        let room = room.clone();
        tokio::spawn(async move { room.refresh_health().await })
    };
    timeout(
        Duration::from_secs(5),
        updates.wait_for(|status| {
            assert!(status.shards.iter().any(|shard| !shard.readiness.ready()));
            status
                .shards
                .iter()
                .any(|shard| shard.name == "Master" && shard.readiness.missing_shards == ["Caves"])
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(unready(), ["Master"]);
    fs::remove_file(master).unwrap();
    check.await.unwrap().unwrap();
    assert!(unready().is_empty());
    let held = caves.join("hold-connected_shards");
    fs::write(&held, "").unwrap();
    let error = room.refresh_health().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    assert_eq!(error.details()["shards"], json!(["Caves"]));
    assert_eq!(error.details()["command"], "connected_shards");
    assert!(error.details()["cause"]["request_id"].is_string());
    assert_eq!(error.details()["cause"]["written"], true);
    assert_eq!(error.details()["cause"]["accepted"], true);
    assert_eq!(unready(), ["Caves"]);
    fs::remove_file(held).unwrap();
    assert!(
        runtime.exists(),
        "health requested runtime again in the same generation"
    );
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_capture_details_leave_control_ready_and_raw_health_intact() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let query = Envelope::new(Target::Shard("Master".into()), Request::Health {}).unwrap();
    let RoomReply::Native(mut health) = room.invoke(query.clone()).await.unwrap() else {
        panic!("expected native health");
    };
    let initial = room.driver_states();
    assert!(initial["Master"].health.as_ref().unwrap().capture.is_some());
    health["last_error"] = json!([]);
    health["extension"] = json!({"custom":1});
    fs::write(
        temp.path().join("cluster/Master/health-response.json"),
        json!({"ok":true,"data":health}).to_string(),
    )
    .unwrap();
    room.refresh_health().await.unwrap();
    let states = room.driver_states();
    let master = &states["Master"];
    assert!(master.ready);
    assert!(master.health.as_ref().unwrap().capture.is_none());
    assert!(
        matches!(room.invoke(query).await.unwrap(), RoomReply::Native(value) if value == health)
    );
    room.shutdown().await.unwrap();
}

#[tokio::test]
async fn required_health_failure_keeps_status_available_and_allows_recovery() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    room.refresh_health().await.unwrap();
    fs::write(temp.path().join("cluster/unhealthy"), "").unwrap();
    assert_eq!(
        room.refresh_health().await.unwrap_err().code,
        ErrorCode::NotReady
    );
    let status = invoke(&room, Request::Status {}).await.unwrap();
    assert_eq!(status["phase"], "running");
    until(&room, || {
        room.status()
            .shards
            .iter()
            .any(|shard| shard.name == "Caves" && !shard.readiness.control_ready)
    })
    .await;
    fs::remove_file(temp.path().join("cluster/unhealthy")).unwrap();
    room.refresh_health().await.unwrap();
    assert!(room.driver_states().values().all(|state| state.ready));
    room.shutdown().await.unwrap();
    let closed = room.close_telemetry().await.unwrap();
    assert!(closed.output_drained);
    assert!(closed.relays_drained);
    drop(room);
    RoomLock::try_acquire(temp.path().join("cluster")).unwrap();
}

#[tokio::test]
async fn repeated_start_on_another_runtime_keeps_the_room_locked_until_native_reap() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let pids: Vec<_> = room
        .driver_states()
        .values()
        .map(|state| state.pid)
        .collect();
    let directory = temp.path().join("cluster");
    let dropped_directory = directory.clone();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(invoke(&room, Request::Start {}))
            .unwrap();
        drop(room);
        assert!(RoomLock::try_acquire(dropped_directory).is_err());
    })
    .join()
    .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            if RoomLock::try_acquire(&directory).is_ok() {
                break;
            }
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    for pid in pids {
        assert_eq!(unsafe { libc::kill(pid as i32, 0) }, -1);
    }
}

#[tokio::test]
async fn priority_shutdown_interrupts_pending_work_and_reaps_cleanly() {
    for (target, request, check) in [
        (Target::Room, Request::Start {}, "connected_shards"),
        (
            Target::Shard("Master".into()),
            Request::Execute {
                source: "return true".into(),
            },
            "evaluate",
        ),
        (
            Target::Room,
            Request::Regenerate {
                seeds: Default::default(),
                expected_session_id: None,
                require_empty: None,
            },
            "connected_shards",
        ),
    ] {
        let (temp, room) = room().await;
        if !matches!(request, Request::Start {}) {
            invoke(&room, Request::Start {}).await.unwrap();
        }
        let master = temp.path().join("cluster/Master");
        let hold = master.join(format!("hold-{check}"));
        let waiting = master.join(format!("{check}-waiting"));
        fs::write(&hold, "").unwrap();
        let mut operation = Box::pin(room.invoke(Envelope::new(target, request).unwrap()));
        assert!(futures::poll!(&mut operation).is_pending());
        until(&room, || waiting.exists()).await;
        let mut shutdown = Box::pin(room.shutdown_priority());
        assert!(futures::poll!(&mut shutdown).is_pending());
        assert_eq!(
            invoke(&room, Request::Save {}).await.unwrap_err().code,
            ErrorCode::NotReady
        );
        let interrupted = timeout(Duration::from_secs(2), operation).await;
        fs::remove_file(hold).unwrap();
        let stopped = shutdown.await.unwrap();
        let error = interrupted.expect("shutdown owns cleanup").unwrap_err();
        assert_eq!(error.code, ErrorCode::Unknown);
        assert!(error.details()["cleanup"].is_null());
        assert!(stopped.shards.iter().all(|shard|matches!(&shard.result,Outcome::Success{value} if !value.forced && value.output_drained)));
        assert!(!room.requires_container_restart());
        assert_eq!(room.status().phase, Phase::Stopped);
    }
}

#[tokio::test]
async fn dropping_the_priority_shutdown_waiter_still_reaps_and_reopens_admission() {
    let (_temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let mut shutdown = Box::pin(room.shutdown_priority());
    assert!(futures::poll!(&mut shutdown).is_pending());
    drop(shutdown);
    until(&room, || room.status().phase == Phase::Stopped).await;
    room.while_stopped().await.unwrap();
}

#[tokio::test]
async fn archive_export_does_not_stop_or_mutate_a_running_room() {
    let (temp, room) = room().await;
    invoke(&room, Request::Start {}).await.unwrap();
    let before = room.status();
    let prepared = dst_server::archive::prepare(
        &dst_server::runtime::files::RoomReader::open(temp.path().join("cluster")).unwrap(),
        1,
        &dst_server::archive::ExportOptions {
            archive_root: Some("fixture".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let mut archive = prepared.compress().await.unwrap();
    use std::io::Read;
    let mut signature = [0; 6];
    archive.file_mut().read_exact(&mut signature).unwrap();
    assert_eq!(&signature, b"7z\xbc\xaf\x27\x1c");
    let after = room.status();
    assert_eq!(after.phase, Phase::Running);
    assert_eq!(
        after
            .shards
            .iter()
            .map(|shard| shard.pid)
            .collect::<Vec<_>>(),
        before
            .shards
            .iter()
            .map(|shard| shard.pid)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        serde_json::to_value(&after.operations).unwrap(),
        serde_json::to_value(&before.operations).unwrap()
    );
    room.shutdown().await.unwrap();
}

use super::*;
use crate::test_support::{GAME_FIXTURE, wait_for, write_executable, write_marker};
use std::fs;

fn fixture() -> (tempfile::TempDir, Arc<Room>) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("cluster");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("cluster.ini"), "[SHARD]\nshard_enabled=true\nmaster_port=19000\nmaster_ip=127.0.0.1\ncluster_key=fixture\n").unwrap();
    for (name, id, port) in [("Master", 1, 19100), ("Caves", 2, 19200)] {
        fs::create_dir(root.join(name)).unwrap();
        fs::write(root.join(name).join("server.ini"), format!("[NETWORK]\nserver_port={port}\n[SHARD]\nis_master={}\nid={id}\nname={name}\n[STEAM]\nmaster_server_port={}\n", id == 1, port + 1)).unwrap();
    }
    let game = temporary.path().join("game.py");
    write_executable(&game, GAME_FIXTURE);
    let room = Room::open(
        root,
        game,
        DriverOptions::default(),
        EventHub::default(),
        Default::default(),
    )
    .unwrap();
    (temporary, room)
}

async fn start(room: &Arc<Room>) {
    room.invoke(Envelope::new(Target::Room, Request::Start {}).unwrap())
        .await
        .unwrap();
}

fn context() -> OperationContext {
    OperationContext::new(Source::Signal, Layer::Policy, None)
}

#[tokio::test]
async fn running_save_publishes_completion_and_drop_drains_the_native_tail() {
    let (_temporary, room) = fixture();
    start(&room).await;
    assert_eq!(room.status().phase, Phase::Running);
    let local = room.local_log().clone();
    let mut records = local.events.subscribe_for_test(StreamKind::Lifecycle);
    let saved = room
        .invoke(Envelope::new(Target::Room, Request::Save {}).unwrap())
        .await
        .unwrap();
    assert!(matches!(saved, RoomReply::Bool(true)));
    assert!(records.drain().iter().any(|record| {
        let status = &record["status"];
        let last = &status["operations"]["last"];
        record["event"] == "room_status"
            && status["phase"] == "running"
            && last["method"] == "save"
            && last["completed_at_ns"].is_u64()
            && last["error"].is_null()
    }));

    let root = room.directory.clone();
    let waiting = root.join("Master/fault-waiting");
    write_marker(&root.join("Master/fault-mode"), "diagnostic-hold");
    // Keep this single-thread runtime still until both pipe writes precede the final drop.
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while !waiting.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "fixture did not write its tail"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let weak = Arc::downgrade(&room);
    drop(room);
    assert!(weak.upgrade().is_none());
    wait_for(|| local.output.stats().closed).await;
    assert!(local.output.close().await);
    let stats = local.output.stats();
    assert_eq!(stats.written, stats.accepted);
    assert_eq!(stats.dropped, 0);
    let _lock = RoomLock::try_acquire(&root).unwrap();

    let tail = records.drain();
    let master = || {
        tail.iter()
            .filter(|log| log["attributes"]["dst.shard.name"] == "Master")
    };
    assert_eq!(
        master()
            .filter(|log| {
                log["event_name"] == "dst.runtime.diagnostic" && log["body"]["kind"] == "lua_error"
            })
            .count(),
        1
    );
    assert_eq!(
        master()
            .filter(|log| {
                log["event_name"] == "dst.telemetry.coverage"
                    && log["body"]["shard_loss"]["invalid_telemetry"] == 1
            })
            .count(),
        1
    );
}

fn notice(delay: f64) -> Countdown {
    Countdown {
        template: "stop {remaining}".into(),
        delay,
        interval: 30.0,
        parameters: Default::default(),
    }
}

#[test]
fn shortened_gentleman_shutdown_keeps_reminders_aligned_with_first_confirmation() {
    let mut intent = StopIntent::for_request("stop", &Request::gentleman_shutdown()).unwrap();
    let confirmed = intent.next.unwrap() + Duration::from_secs(2);
    let at = |seconds| confirmed + Duration::from_secs(seconds);
    intent.shorten_notice(at(34));
    let notice = intent.notice.as_ref().unwrap();
    let deadline = intent.deadline.unwrap();
    let first = intent.next_notice(notice, deadline, confirmed);
    assert_eq!(first, at(10));
    intent.next = Some(first);
    intent.outcome = NoticeOutcome::Accepted;
    assert_eq!(intent.next_notice(notice, deadline, at(11)), at(20));
    assert_eq!(intent.next_notice(notice, deadline, at(27)), at(30));
    assert_eq!(intent.next_notice(notice, deadline, at(31)), at(34));
}

#[tokio::test]
async fn stop_reservation_transfers_notice_facts_and_child_cleanup_ownership() {
    let (_temporary, room) = fixture();
    let parent = OperationContext::new(Source::Rpc, Layer::Request, None);
    let child = parent.child(Layer::Room);
    let planned = Some(notice(0.15));
    let mut reservation = room
        .reserve_stop(StopIntent::new(&parent.id, planned.clone()))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    let next = deadline - Duration::from_millis(30);
    room.stop_intent.send_modify(|intent| {
        let intent = intent.as_mut().unwrap();
        intent.deadline = Some(deadline);
        intent.next = Some(next);
        intent.outcome = NoticeOutcome::Accepted;
    });
    let resources = reservation.handoff(&child).unwrap();
    drop(reservation);
    room.clear_stop_intent(&parent.id);
    let unrelated = context();
    room.run_stop_notice(&unrelated.id, Some(&unrelated))
        .await
        .unwrap();
    let intent = room.stop_intent.borrow().clone().unwrap();
    assert_eq!(intent.id, child.id);
    assert_eq!(intent.notice, planned);
    assert_eq!(intent.deadline, Some(deadline));
    assert_eq!(intent.next, Some(next));
    assert!(intent.outcome == NoticeOutcome::Accepted);
    assert_eq!(room.requests.available_permits(), 63);
    assert_eq!(room.mutation.available_permits(), 0);
    room.clear_stop_intent(&child.id);
    drop(resources);
    assert!(room.stop_intent.borrow().is_none());
    assert_eq!(room.requests.available_permits(), 64);
    assert_eq!(room.mutation.available_permits(), 1);
    room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn rejected_stop_handoffs_release_permits_and_preserve_the_current_owner() {
    for scenario in ["wrong_parent", "interrupted", "service", "replaced"] {
        let (_temporary, room) = fixture();
        let parent = OperationContext::new(Source::Rpc, Layer::Request, None);
        let other = context();
        let mut reservation = room
            .reserve_stop(StopIntent::new(&parent.id, None))
            .unwrap();
        let child = if scenario == "wrong_parent" {
            other.child(Layer::Room)
        } else {
            parent.child(Layer::Room)
        };
        match scenario {
            "interrupted" => room.interrupt(),
            "service" => room.begin_service_shutdown(ShutdownDeadlines::new(Instant::now())),
            "replaced" => {
                room.stop_intent
                    .send_replace(Some(StopIntent::new(&other.id, Some(notice(0.15)))));
            }
            _ => {}
        }
        let error = match reservation.handoff(&child) {
            Ok(_) => panic!("{scenario} must fail before child admission"),
            Err(error) => error,
        };
        assert_eq!(
            error.code,
            if scenario == "service" {
                ErrorCode::NotReady
            } else {
                ErrorCode::Unknown
            }
        );
        drop(reservation);
        assert_eq!(room.requests.available_permits(), 64);
        assert_eq!(room.mutation.available_permits(), 1);
        let intent = room.stop_intent.borrow().clone();
        match scenario {
            "service" => {
                let intent = intent.unwrap();
                assert_eq!(intent.id, parent.id);
                assert!(intent.notice.is_none());
            }
            "replaced" => assert_eq!(intent.unwrap().id, other.id),
            _ => assert!(intent.is_none()),
        }
        room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn late_sibling_failure_is_not_hidden_by_cleanup() {
    for mode in ["generation-exit", "clean", "forced"] {
        let (_temporary, room) = fixture();
        start(&room).await;
        let permit = room.mutation.clone().acquire_owned().await.unwrap();
        write_marker(&room.directory.join("Master/fault-mode"), "decode");
        wait_for(|| room.status().phase == Phase::Failed).await;
        let first = room.last_failure().unwrap();
        assert!(!first.shards["Caves"].failed);
        match mode {
            "generation-exit" => {
                write_marker(&room.directory.join("Caves/fault-mode"), mode);
                wait_for(|| !room.driver_states()["Caves"].running).await;
            }
            "forced" => {
                room.drivers()["Caves"].request_kill();
                wait_for(|| !room.driver_states()["Caves"].running).await;
            }
            _ => {}
        }
        drop(permit);
        let _ = room.wait_fault_cleanup().await;
        let record = room.last_failure().unwrap();
        assert_eq!(json!(record.trigger), json!(first.trigger));
        assert_eq!(record.cause, first.cause);
        assert_eq!(
            json!(record.shards["Caves"].cause),
            json!(first.shards["Caves"].cause)
        );
        assert_eq!(
            record.shards["Caves"].failed,
            mode == "generation-exit",
            "{mode}"
        );
        assert!(record.complete);
        assert!(
            record
                .shards
                .values()
                .all(|shard| shard.exit.as_ref().unwrap().output_drained)
        );
        assert_eq!(
            matches!(record.classification, recovery::Failure::Unknown),
            mode == "generation-exit"
        );
        if mode == "generation-exit" {
            assert!(!record.shards["Caves"].evidence_current);
            assert!(
                room.with_lock(|lock| recovery::load(lock)).unwrap()
                    == recovery::RecoveryState::Clear {}
            );
        }
        room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn failure_write_retries_the_same_observation_without_counting_it_twice() {
    for published in [false, true] {
        let (_temporary, room) = fixture();
        start(&room).await;
        let mut events = room
            .local_log()
            .events
            .subscribe_for_test(StreamKind::Lifecycle);
        fs::write(
            room.directory
                .join("Master/save/session/S_Master/0000000005"),
            b"bad",
        )
        .unwrap();
        let blocked = room.directory.join(".dst-config-write.tmp");
        fs::create_dir(&blocked).unwrap();
        write_marker(&room.directory.join("Master/fault-mode"), "decode");
        wait_for(|| room.status().phase == Phase::Failed).await;
        assert_eq!(
            room.wait_fault_cleanup().await.unwrap_err().code,
            ErrorCode::Internal
        );
        let failure = room.last_failure().unwrap();
        assert!(failure.complete);
        assert_eq!(
            recovery::load(room.reader()).unwrap(),
            recovery::RecoveryState::Clear {}
        );
        room.finish_failure().unwrap_err();
        fs::remove_dir(blocked).unwrap();
        if published {
            // A directory sync error can leave the rename visible before the retry.
            room.with_lock(|lock| recovery::observe_failure(lock, &failure.classification))
                .unwrap();
        }
        room.finish_failure().unwrap();
        room.finish_failure().unwrap();
        assert!(matches!(
            recovery::load(room.reader()).unwrap(),
            recovery::RecoveryState::Observed { .. }
        ));
        room.close_telemetry().await.unwrap();
        assert_eq!(
            events
                .drain()
                .iter()
                .filter(|event| event["body"]["stage"] == "failure_finalized")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn failed_evidence_write_stays_conservative_after_cancellation() {
    for cancel in [false, true] {
        let (_temporary, room) = fixture();
        start(&room).await;
        let permit = room.mutation.clone().acquire_owned().await.unwrap();
        write_marker(&room.directory.join("Master/fault-mode"), "decode");
        wait_for(|| room.status().phase == Phase::Failed).await;
        let hold = room.directory.join("Caves/fault-mode");
        write_marker(&hold, "generation-hold");
        wait_for(|| {
            room.directory.join("Caves/fault-waiting").exists()
                && !room.driver_states()["Caves"].ready
        })
        .await;
        let blocked_write = room.directory.join(".dst-config-write.tmp");
        fs::create_dir(&blocked_write).unwrap();
        let mut stopping = Box::pin(room.stop_inner(false, None));
        assert!(futures::poll!(&mut stopping).is_pending());
        wait_for(|| room.driver_states()["Caves"].stopping).await;
        fs::remove_dir(blocked_write).unwrap();
        if cancel {
            drop(stopping);
            fs::remove_file(hold).unwrap();
            wait_for(|| !room.driver_states()["Caves"].running).await;
            let _ = room.stop_inner(false, None).await;
        } else {
            fs::remove_file(hold).unwrap();
            let _ = stopping.await;
        }
        drop(permit);
        let _ = room.wait_fault_cleanup().await;
        let record = room.last_failure().unwrap();
        assert!(record.complete);
        assert!(
            matches!(record.classification, recovery::Failure::Unknown),
            "cancel={cancel}"
        );
        assert!(
            record
                .shards
                .values()
                .all(|shard| shard.exit.as_ref().unwrap().output_drained)
        );
        room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn initial_failure_write_error_cannot_become_agent_interruption() {
    let (_temporary, room) = fixture();
    start(&room).await;
    let permit = room.mutation.clone().acquire_owned().await.unwrap();
    let blocked_write = room.directory.join(".dst-config-write.tmp");
    fs::create_dir(&blocked_write).unwrap();
    let mut fault =
        Box::pin(room.force_fault(Error::new(ErrorCode::Transport, "observed control failure")));
    assert!(futures::poll!(&mut fault).is_pending());
    drop(fault);
    fs::remove_dir(blocked_write).unwrap();
    drop(permit);
    room.wait_fault_cleanup().await.unwrap();
    assert!(room.last_failure().unwrap().complete);
    assert!(
        room.with_lock(|lock| recovery::load(lock)).unwrap() == recovery::RecoveryState::Clear {}
    );
    assert!(
        room.driver_states()
            .values()
            .all(|state| !state.running && state.exit.as_ref().unwrap().output_drained)
    );
    room.close_telemetry().await.unwrap();
}

#[tokio::test]
async fn service_shortens_an_inflight_or_sleeping_notice_without_restarting_it() {
    for sending in [true, false] {
        let (_temporary, room) = fixture();
        start(&room).await;
        let hold = room.directory.join("Master/hold-announce");
        if sending {
            fs::write(&hold, "").unwrap();
        }
        let copy = room.clone();
        let request = tokio::spawn(async move {
            copy.invoke(
                Envelope::new(
                    Target::Room,
                    Request::Stop {
                        notice: Some(notice(60.0)),
                    },
                )
                .unwrap(),
            )
            .await
        });
        wait_for(|| {
            room.stop_intent.borrow().as_ref().is_some_and(|intent| {
                intent.outcome
                    == if sending {
                        NoticeOutcome::Sending
                    } else {
                        NoticeOutcome::Accepted
                    }
            })
        })
        .await;
        if sending {
            wait_for(|| room.directory.join("Master/announce-waiting").exists()).await;
        }
        let at = Instant::now();
        let deadlines = ShutdownDeadlines::new(at);
        let context = context();
        room.begin_service_shutdown(deadlines);
        room.set_service_stop_plan(
            Some((notice(60.0), at + Duration::from_millis(180))),
            &context,
        );
        if sending {
            fs::remove_file(hold).unwrap();
        }
        timeout(
            Duration::from_secs(2),
            room.shutdown_service(deadlines, &context),
        )
        .await
        .unwrap()
        .unwrap();
        request.await.unwrap().unwrap();
        assert!(at.elapsed() < Duration::from_secs(1));
        assert_eq!(
            fs::read_to_string(room.directory.join("announcements"))
                .unwrap()
                .lines()
                .count(),
            2
        );
        assert!(!room.requires_container_restart());
        room.close_telemetry().await.unwrap();
    }
}

#[tokio::test]
async fn planned_and_explicit_stop_notices_keep_their_original_boundary() {
    for (delay, planned, expected_count) in [(0.12, 3600.0, 2), (60.0, 0.12, 2), (60.0, 0.0, 1)] {
        let (_temporary, room) = fixture();
        start(&room).await;
        let context = context();
        let at = Instant::now();
        let deadlines = ShutdownDeadlines::new(at);
        room.begin_service_shutdown(deadlines);
        room.set_service_stop_plan(
            Some((notice(delay), at + Duration::from_secs_f64(planned))),
            &context,
        );
        timeout(
            Duration::from_secs(2),
            room.shutdown_service(deadlines, &context),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(at.elapsed() < Duration::from_secs(1));
        assert_eq!(
            fs::read_to_string(room.directory.join("announcements"))
                .unwrap()
                .lines()
                .count(),
            expected_count
        );
    }
    for request in [
        Request::Start {},
        Request::Restart { notice: None },
        Request::UpdateMods {
            notice: None,
            restart: true,
        },
    ] {
        let (_temporary, room) = fixture();
        if !matches!(request, Request::Start {}) {
            start(&room).await;
        }
        let mut invocation = Box::pin(room.invoke(Envelope::new(Target::Room, request).unwrap()));
        assert!(futures::poll!(&mut invocation).is_pending());
        let deadlines = ShutdownDeadlines::new(Instant::now());
        let context = context();
        room.begin_service_shutdown(deadlines);
        assert!(
            timeout(Duration::from_secs(2), &mut invocation)
                .await
                .unwrap()
                .is_err()
        );
        timeout(
            Duration::from_secs(2),
            room.shutdown_service(deadlines, &context),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!room.directory.join("announcements").exists());
        assert!(!room.requires_container_restart());
        assert!(room.driver_states().values().all(|state| !state.running));
        assert!(room.while_stopped().await.is_err());
        assert!(room.last_failure().is_none());
    }
}

#[tokio::test]
async fn service_skips_unavailable_worlds_and_records_notice_outcomes() {
    for outcome in [
        "accepted",
        "rejected",
        "error",
        "unknown",
        "no_running_world",
        "master_unavailable",
    ] {
        let (_temporary, room) = fixture();
        if outcome != "no_running_world" {
            start(&room).await;
        }
        if outcome == "master_unavailable" {
            let master = room.drivers.lock().unwrap().remove("Master").unwrap();
            master.stop(Duration::from_secs(2)).await.unwrap();
        }
        let response = match outcome {
            "rejected" => Some(json!({"ok":true,"data":false})),
            "error" => Some(json!({"ok":false,"error":"lua_error"})),
            "unknown" => Some(json!({"ok":false,"error":"indeterminate"})),
            _ => None,
        };
        if let Some(response) = response {
            fs::write(
                room.directory.join("announce-response.json"),
                response.to_string(),
            )
            .unwrap();
        }
        let mut records = room
            .telemetry
            .local
            .events
            .subscribe_for_test(StreamKind::Lifecycle);
        let context = context();
        let at = Instant::now();
        let deadlines = ShutdownDeadlines::new(at);
        room.begin_service_shutdown(deadlines);
        room.set_service_stop_plan(Some((notice(0.1), at + Duration::from_secs(2))), &context);
        timeout(
            Duration::from_secs(2),
            room.shutdown_service(deadlines, &context),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!room.requires_container_restart());
        room.close_telemetry().await.unwrap();
        let records = records.drain();
        assert!(
            records.iter().any(
                |record| record["event_name"] == "dst.server.shutdown_notice"
                    && (record["body"]["outcome"] == outcome
                        || record["body"]["reason"] == outcome)
            ),
            "{outcome}"
        );
        assert!(
            !records
                .iter()
                .any(|record| record["body"]["stage"] == "failure_finalized"
                    && record["severity_text"] == "ERROR")
        );
    }
}

#[tokio::test]
async fn a_fault_interrupts_the_notice_and_finishes_before_telemetry_close() {
    for persistence_failure in [false, true] {
        let (_temporary, room) = fixture();
        start(&room).await;
        let mut records = room
            .telemetry
            .local
            .events
            .subscribe_for_test(StreamKind::Lifecycle);
        let context = context();
        let deadlines = ShutdownDeadlines::new(Instant::now());
        room.begin_service_shutdown(deadlines);
        let copy = room.clone();
        let shutdown =
            tokio::spawn(async move { copy.shutdown_service(deadlines, &context).await });
        wait_for(|| {
            room.stop_intent
                .borrow()
                .as_ref()
                .is_some_and(|intent| intent.outcome == NoticeOutcome::Accepted)
        })
        .await;
        let mut fault =
            Box::pin(room.force_fault(Error::new(ErrorCode::NotReady, "fixture fault")));
        assert!(futures::poll!(&mut fault).is_pending());
        drop(fault);
        assert!(room.requires_container_restart());
        let state_path = room.directory.join(crate::files::STATE_FILE);
        let before = fs::read(&state_path).unwrap_or_else(|_| b"{}".to_vec());
        let mut second = None;
        if persistence_failure {
            fs::write(&state_path, "[").unwrap();
            let mut repeated =
                Box::pin(room.force_fault(Error::new(ErrorCode::Internal, "another fault")));
            assert!(futures::poll!(&mut repeated).is_pending());
            fs::write(&state_path, &before).unwrap();
            second = Some(repeated);
        }
        timeout(Duration::from_secs(3), shutdown)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Some(second) = second {
            second.await.unwrap();
        }
        room.close_telemetry().await.unwrap();
        let records = records.drain();
        assert!(
            records
                .iter()
                .any(|record| record["body"]["method"] == "fault_cleanup"
                    && record["body"]["phase"] == "finished")
        );
        assert_eq!(
            records
                .iter()
                .filter(|record| record["body"]["stage"] == "persistence_failed")
                .count(),
            0
        );
        let failure = room.last_failure().unwrap();
        assert_eq!(failure.trigger.code, Some(ErrorCode::NotReady));
        assert!(failure.complete);
    }
}

#[tokio::test]
async fn notices_wait_from_confirmation_and_release_the_driver_after_five_seconds() {
    for stage in ["first", "confirmed", "reminder", "final"] {
        let (_temporary, room) = fixture();
        start(&room).await;
        let hold = room.directory.join("Master/hold-announce");
        if stage == "first" || stage == "confirmed" {
            fs::write(&hold, "").unwrap();
        }
        let mut records = room
            .telemetry
            .local
            .events
            .subscribe_for_test(StreamKind::Lifecycle);
        let context = context();
        let at = Instant::now();
        let deadlines = ShutdownDeadlines::new(at);
        room.begin_service_shutdown(deadlines);
        let mut planned = notice(if stage == "first" { 60.0 } else { 0.3 });
        if stage == "reminder" {
            planned.interval = 0.1;
        }
        room.set_service_stop_plan(Some((planned, at + Duration::from_secs(60))), &context);
        let copy = room.clone();
        let shutdown =
            tokio::spawn(async move { copy.shutdown_service(deadlines, &context).await });
        if stage == "first" {
            wait_for(|| room.directory.join("Master/announce-waiting").exists()).await;
            tokio::time::sleep(Duration::from_millis(5100)).await;
            fs::remove_file(&hold).unwrap();
        } else {
            if stage == "confirmed" {
                wait_for(|| room.directory.join("Master/announce-waiting").exists()).await;
                tokio::time::sleep(Duration::from_millis(150)).await;
                fs::remove_file(&hold).unwrap();
            }
            wait_for(|| {
                room.stop_intent
                    .borrow()
                    .as_ref()
                    .is_some_and(|intent| intent.outcome == NoticeOutcome::Accepted)
            })
            .await;
            if stage == "reminder" {
                fs::write(
                    room.directory.join("announce-response.json"),
                    r#"{"ok":false,"error":"lua_error"}"#,
                )
                .unwrap();
            }
            if stage == "final" {
                fs::write(&hold, "").unwrap();
                wait_for(|| room.directory.join("Master/announce-waiting").exists()).await;
                tokio::time::sleep(Duration::from_millis(5100)).await;
                fs::remove_file(&hold).unwrap();
            }
        }
        timeout(Duration::from_secs(2), shutdown)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let elapsed = at.elapsed();
        if stage == "confirmed" {
            assert!(elapsed >= Duration::from_millis(450));
        }
        if stage == "reminder" {
            assert!(elapsed < Duration::from_secs(1));
        }
        if stage == "first" || stage == "final" {
            assert!(elapsed < Duration::from_secs(7));
        }
        let announcements = fs::read_to_string(room.directory.join("announcements")).unwrap();
        if stage == "first" {
            assert_eq!(announcements.lines().count(), 1);
        }
        assert!(!room.requires_container_restart());
        room.close_telemetry().await.unwrap();
        let records = records.drain();
        let outcomes: Vec<_> = records
            .iter()
            .filter(|record| record["event_name"] == "dst.server.shutdown_notice")
            .collect();
        if stage == "first" || stage == "final" {
            assert!(
                outcomes
                    .iter()
                    .any(|record| record["body"]["stage"] == stage
                        && record["body"]["outcome"] == "unknown"
                        && record["body"]["written"] == true)
            );
        }
        if stage == "reminder" {
            assert!(
                outcomes
                    .iter()
                    .any(|record| record["body"]["stage"] == "reminder"
                        && record["body"]["outcome"] == "error")
            );
        }
    }
}

#[tokio::test]
async fn service_deadlines_reap_every_shard_without_waiting_for_the_room_permit() {
    for expired in [false, true] {
        let (_temporary, room) = fixture();
        fs::write(room.directory.join("ignore-term"), "").unwrap();
        fs::write(room.directory.join("hang-shutdown"), "").unwrap();
        start(&room).await;
        let drivers = room.drivers();
        let master = drivers["Master"].clone();
        let mut original = Box::pin(master.stop(Duration::from_secs(30)));
        assert!(futures::poll!(&mut original).is_pending());
        wait_for(|| {
            fs::read_to_string(room.directory.join("Master/native-lifecycle"))
                .unwrap()
                .contains("shutdown\n")
        })
        .await;
        drop(original);
        let permit = room.mutation.clone().acquire_owned().await.unwrap();
        let at = Instant::now();
        let mut deadlines = ShutdownDeadlines::new(at);
        deadlines.native = if expired {
            at - Duration::from_secs(1)
        } else {
            at + Duration::from_millis(80)
        };
        deadlines.terminate = if expired {
            at - Duration::from_millis(500)
        } else {
            at + Duration::from_millis(160)
        };
        room.begin_service_shutdown(deadlines);
        let context = context();
        timeout(
            Duration::from_secs(2),
            room.enforce_service_deadlines(deadlines, &context),
        )
        .await
        .unwrap();
        for driver in drivers.values() {
            let exit = timeout(Duration::from_secs(2), driver.wait())
                .await
                .unwrap()
                .unwrap();
            assert!(exit.forced && exit.output_drained);
            assert_eq!(unsafe { libc::kill(driver.snapshot().pid as i32, 0) }, -1);
        }
        assert!(at.elapsed() < Duration::from_secs(1));
        let report = master.stop(Duration::from_secs(30)).await.unwrap();
        assert!(report.forced && report.output_drained);
        assert_eq!(
            fs::read_to_string(room.directory.join("Master/native-lifecycle"))
                .unwrap()
                .matches("shutdown\n")
                .count(),
            1
        );
        drop(permit);
        room.close_telemetry().await.unwrap();
    }
}

use super::*;
use crate::{
    driver::{DriverState, LoadFailure, Runtime},
    process::ExitSummary,
};
use serde_json::json;

fn path(session: &str, id: u64) -> String {
    format!("save/session/{session}/{id:010}")
}

fn catalogs() -> (BTreeSet<String>, Catalogs) {
    let required = BTreeSet::from(["Caves".into(), "Master".into()]);
    let catalogs = ["Caves", "Master"]
        .into_iter()
        .map(|name| {
            let session = format!("SESSION_{name}");
            let snapshots = [54, 53, 52, 51]
                .into_iter()
                .map(|id| Snapshot {
                    snapshot_id: id,
                    world_file: Some(path(&session, id)),
                })
                .collect();
            (
                name.to_owned(),
                Catalog {
                    latest_world_file: path(&session, 54),
                    session_id: session,
                    snapshots,
                },
            )
        })
        .collect();
    (required, catalogs)
}

#[test]
fn clear_and_used_refuse_pending_recovery_fields() {
    for phase in ["clear", "used"] {
        let document = json!({"recovery":{"phase":phase,"target":{"snapshot_id":52}}});
        assert!(decode(document.as_object().unwrap()).is_err());
    }
}

#[test]
fn failed_load_needs_new_progress_before_discarding_missing_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let mut room = RoomLock::try_acquire(temp.path()).unwrap();
    let save = temp.path().join("Master/save");
    let session = save.join("session/SESSION");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(
        save.join("shardindex"),
        r#"return {session_id="SESSION",server={}}"#,
    )
    .unwrap();
    std::fs::write(session.join("0000000052"), b"older").unwrap();
    let world = session.join("0000000054");
    let newer = session.join("0000000055");
    std::fs::write(&world, b"failed").unwrap();
    let failure = FailedLoad {
        session_id: "SESSION".into(),
        world_file: path("SESSION", 54),
    };
    observe_failure(
        &mut room,
        &Failure::LoadFailure {
            shards: [("Master".into(), failure)].into(),
        },
    )
    .unwrap();
    let observed = for_start(&mut room).unwrap();
    assert!(matches!(observed, RecoveryState::Observed { .. }));
    std::fs::remove_file(&world).unwrap();
    let error = for_start(&mut room).unwrap_err();
    assert!(
        format!("{error:#}").contains(world.to_str().unwrap()),
        "{error:#}"
    );
    assert_eq!(load(&room).unwrap(), observed);

    std::fs::write(&newer, b"new progress").unwrap();
    assert_eq!(for_start(&mut room).unwrap(), RecoveryState::Clear {});
    assert_eq!(std::fs::read(newer).unwrap(), b"new progress");
}

#[test]
fn repeated_decode_pins_the_nearest_common_save_and_resumes_only_old_shards() {
    let dir = tempfile::tempdir().unwrap();
    let mut room = RoomLock::try_acquire(dir.path()).unwrap();
    let (required, mut catalogs) = catalogs();
    catalogs
        .get_mut("Caves")
        .unwrap()
        .snapshots
        .retain(|s| s.snapshot_id != 53);
    for (name, catalog) in &catalogs {
        let save = dir.path().join(name).join("save");
        std::fs::create_dir_all(&save).unwrap();
        std::fs::write(
            save.join("shardindex"),
            format!(
                r#"return {{session_id="{}",server={{}}}}"#,
                catalog.session_id
            ),
        )
        .unwrap();
        for snapshot in &catalog.snapshots {
            let path = dir
                .path()
                .join(name)
                .join(snapshot.world_file.as_ref().unwrap());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("world {}", snapshot.snapshot_id)).unwrap();
        }
    }
    let player = dir.path().join("Master/save/session/SESSION_Master/player");
    std::fs::create_dir(&player).unwrap();
    let retained = player.join("0000000052");
    let newest = player.join("0000000055");
    std::fs::write(&retained, "recent player").unwrap();
    std::fs::write(&newest, "newest player").unwrap();
    let failed = |name: &str| FailedLoad {
        session_id: catalogs[name].session_id.clone(),
        world_file: catalogs[name].latest_world_file.clone(),
    };
    let failure = Failure::LoadFailure {
        shards: [("Master".into(), failed("Master"))].into(),
    };
    observe_failure(&mut room, &failure).unwrap();
    let index = dir.path().join("Master/save/shardindex");
    let correct = std::fs::read(&index).unwrap();
    std::fs::write(&index, r#"return {session_id="OTHER",server={}}"#).unwrap();
    assert!(live_start(&mut room).is_err());
    std::fs::write(&index, correct).unwrap();
    live_start(&mut room).unwrap();
    assert!(select_target(&mut room, &required, &catalogs).is_err());
    observe_failure(&mut room, &Failure::Retryable).unwrap();
    assert_eq!(load(&room).unwrap(), RecoveryState::Clear {});
    observe_failure(&mut room, &failure).unwrap();
    let both = Failure::LoadFailure {
        shards: [
            ("Master".into(), failed("Master")),
            ("Caves".into(), failed("Caves")),
        ]
        .into(),
    };
    observe_failure(&mut room, &both).unwrap();
    assert!(
        matches!(load(&room).unwrap(), RecoveryState::Confirmed { files, rollback_before: 54 } if files.len() == 2)
    );
    let mut gap = catalogs.clone();
    gap.get_mut("Caves")
        .unwrap()
        .snapshots
        .retain(|s| s.snapshot_id != 52);
    assert!(
        select_target(&mut room, &required, &gap)
            .unwrap_err()
            .to_string()
            .contains("55 to 51")
    );
    assert!(newest.exists());
    let location = player.join("savelocation");
    let moves = |entries: &[(u32, u32)]| {
        let mut result = vec![0x81];
        for (id, shard) in entries {
            result.extend(id.to_be_bytes());
            result.extend(shard.to_be_bytes());
        }
        result
    };
    let original_location = moves(&[(52, 2), (54, 1)]);
    for invalid in [vec![0x82], vec![0x81, 0], moves(&[(55, 1), (52, 2)])] {
        std::fs::write(&location, invalid).unwrap();
        let error = select_target(&mut room, &required, &catalogs).unwrap_err();
        assert!(format!("{error:#}").contains("player location"));
    }
    std::fs::write(&location, moves(&[(52, 2), (56, 1)])).unwrap();
    assert!(
        select_target(&mut room, &required, &catalogs)
            .unwrap_err()
            .to_string()
            .contains("56 to 52")
    );
    std::fs::write(&location, &original_location).unwrap();
    let target = select_target(&mut room, &required, &catalogs)
        .unwrap()
        .unwrap();
    assert_eq!(target.snapshot_id, 52);
    drop(room);
    let mut room = RoomLock::try_acquire(dir.path()).unwrap();
    let RecoveryState::Pinned { target } = load(&room).unwrap() else {
        panic!()
    };
    std::fs::write(&location, moves(&[(52, 1), (54, 1)])).unwrap();
    assert!(replay_shards(&room, &target, &catalogs).is_err());
    std::fs::write(&location, &original_location).unwrap();
    std::fs::write(&retained, "rewritten at same number").unwrap();
    assert!(replay_shards(&room, &target, &catalogs).is_err());
    std::fs::write(&retained, "recent player").unwrap();
    assert_eq!(replay_shards(&room, &target, &catalogs).unwrap(), required);
    let master = catalogs.get_mut("Master").unwrap();
    master.latest_world_file = path(&master.session_id, 52);
    master.snapshots.retain(|s| s.snapshot_id <= 52);
    for id in [53, 54] {
        std::fs::remove_file(dir.path().join("Master").join(path(&master.session_id, id))).unwrap();
    }
    assert!(replay_shards(&room, &target, &catalogs).is_err());
    std::fs::remove_file(&newest).unwrap();
    assert!(replay_shards(&room, &target, &catalogs).is_err());
    std::fs::write(&location, moves(&[(52, 2)])).unwrap();

    assert_eq!(
        replay_shards(&room, &target, &catalogs).unwrap(),
        BTreeSet::from(["Caves".into()])
    );
    mark_prepared(&mut room, &target).unwrap();
    observe_failure(&mut room, &failure).unwrap();
    reset_after_stable(&mut room, STABLE_RESET - Duration::from_secs(1)).unwrap();
    assert_eq!(
        load(&room).unwrap(),
        RecoveryState::Used {
            shards: required.clone()
        }
    );
    assert!(select_target(&mut room, &required, &catalogs).is_err());
    reset_after_stable(&mut room, STABLE_RESET).unwrap();
    assert_eq!(load(&room).unwrap(), RecoveryState::Clear {});
    assert!(!dir.path().join(crate::files::STATE_FILE).exists());
}

#[test]
fn only_verified_native_decode_failures_allow_rollback() {
    let record = json!({"nonce":"fixture","generation":1,"event":"world_load_failed",
            "session_id":"SESSION","world_file":"session/SESSION/0000000002","phase":"decode",
            "reason":"parse_failed","read_succeeded":true,"callback_entered":false,"source_bytes":4,"decoder_unchanged":true});
    let state = DriverState {
        shard: "Master".into(),
        pid: 1,
        process_id: ulid::Ulid::generate().to_string(),
        nonce: "fixture".into(),
        generation: Some(1),
        load_failure: Some(LoadFailure::parse(&record)),
        exit: Some(ExitSummary {
            returncode: Some(1),
            forced: false,
            output_drained: true,
            protocol_error: None,
            stats: Default::default(),
        }),
        ..DriverState::default()
    };
    let trigger = FailureTrigger {
        command: None,
        kind: FailureTriggerKind::Operation,
        stage: FailureStage::Startup,
        code: Some(ErrorCode::Timeout),
        operation_id: None,
        observed_at_ms: 0,
        force_requested: false,
    };
    let classify = |states: &[DriverState]| {
        super::classify(
            &states
                .iter()
                .map(|state| {
                    (
                        state.shard.clone(),
                        ShardFailure::capture(Some(state), true),
                    )
                })
                .collect(),
            &trigger,
        )
    };
    assert!(
        matches!(classify(std::slice::from_ref(&state)), Failure::LoadFailure {shards} if shards["Master"].world_file == "session/SESSION/0000000002")
    );
    let mut caves = state.clone();
    caves.shard = "Caves".into();
    let mut earlier = record.clone();
    earlier["world_file"] = json!("session/SESSION/0000000001");
    caves.load_failure = Some(LoadFailure::parse(&earlier));
    for states in [[state.clone(), caves.clone()], [caves, state.clone()]] {
        let Failure::LoadFailure { shards } = classify(&states) else {
            panic!("expected both failed world files");
        };
        assert_eq!(shards.len(), 2);
        assert_eq!(shards["Master"].world_file, "session/SESSION/0000000002");
        assert_eq!(shards["Caves"].world_file, "session/SESSION/0000000001");
    }
    let mut ready = state;
    ready.load_failure = None;
    ready.native_ready = true;
    ready.runtime = Some(Runtime {
        session_id: "SESSION".into(),
        seed: None,
        app_version: None,
        seeded_regeneration: false,
        snapshot: 2,
        shard_id: "1".into(),
        is_master_shard: true,
    });
    ready.session_id = Some("SESSION".into());
    assert!(matches!(
        classify(std::slice::from_ref(&ready)),
        Failure::Retryable
    ));
    let reject = |event: &serde_json::Value| {
        let mut changed = ready.clone();
        changed.load_failure = Some(LoadFailure::parse(event));
        assert!(matches!(classify(&[changed]), Failure::Unknown), "{event}");
    };
    for (field, value) in [
        ("event", json!("world_file_missing")),
        ("session_id", json!("OTHER")),
        ("phase", json!("read")),
        ("read_succeeded", json!(false)),
        ("callback_entered", json!(true)),
        ("source_bytes", json!(0)),
        ("reason", json!("native_error")),
        ("decoder_unchanged", json!(false)),
        ("nonce", json!("stale")),
        ("generation", json!(2)),
        ("world_file", json!("session/SESSION/../outside")),
    ] {
        let mut event = record.clone();
        event[field] = value;
        reject(&event);
        event.as_object_mut().unwrap().remove(field);
        reject(&event);
    }
    let master = BTreeSet::from([ready.shard.clone()]);
    let mut observed = BTreeMap::from([(ready.shard.clone(), ready.clone())]);
    let mut failure =
        FailureRecord::capture("run".into(), trigger.clone(), &master, &observed, &master);
    observed.get_mut("Master").unwrap().load_failure =
        Some(LoadFailure::parse(&json!({"event":"world_load_failed"})));
    failure.finish(&observed);
    assert!(matches!(failure.classification, Failure::Unknown));
    ready.exit.as_mut().unwrap().output_drained = false;
    assert!(matches!(classify(&[ready]), Failure::Unknown));
}

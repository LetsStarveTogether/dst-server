use super::*;
use crate::{recovery::RecoveryState, rpc::EventHub};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

const META: &str = "return { clock={ cycles=2, segs={day=10,dusk=4,night=2}, phase=\"day\", totaltimeinphase=300, remainingtimeinphase=150 } }\0";
const FAKE: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, resource, signal, sys, time
def argument(key): return sys.argv[sys.argv.index(key) + 1]
root = pathlib.Path(argument('-persistent_storage_root')) / argument('-cluster')
shard = argument('-shard')
directory = root / shard
config = json.loads((directory / 'dst_server_driver.json').read_text())['driver']
request = config['control']['recovery']
scenario = (directory / 'scenario').read_text()
(directory / 'pid.tmp').write_text(str(os.getpid()))
(directory / 'pid.tmp').replace(directory / 'pid')
with (directory / 'calls').open('a') as output: output.write(request['mode'] + '\n')
hold = directory / ('hold-' + request['mode'])
if hold.exists():
    (directory / ('waiting-' + request['mode'])).touch()
    while hold.exists(): time.sleep(0.005)
if scenario == 'sleep':
    time.sleep(30)
    sys.exit(0)
if scenario == 'empty': sys.exit(0)
if scenario == 'refuse_apply' and request['mode'] == 'apply':
    record = {'event':'recovery_failed', 'error':'fixture refusal'}
elif request['mode'] == 'catalog':
    assert request == {'mode': 'catalog'}
    record = json.loads((directory / 'catalog').read_text())
else:
    catalog = json.loads((directory / 'catalog').read_text())
    assert request['mode'] == 'apply'
    assert request['original_file'] == catalog['latest_world_file']
    assert request['original_id'] == int(request['original_file'].rsplit('/', 1)[1])
    catalog['latest_world_file'] = request['world_file']
    catalog['snapshots'] = [s for s in catalog['snapshots'] if s['snapshot_id'] <= request['snapshot_id']]
    (directory / 'catalog').write_text(json.dumps(catalog))
    session = directory / 'save/session' / request['session_id']
    for path in session.rglob('*'):
        number = path.name.removesuffix('.meta')
        if number.isdecimal() and int(number) > request['snapshot_id']:
            if scenario != 'retain_player' or path.parent == session: path.unlink()
    changed = not (directory / 'applied').exists()
    (directory / 'applied').write_text(str(request['snapshot_id']))
    record = dict(request, event='recovery_applied', changed=changed)
    if scenario == 'wrong_receipt': record['snapshot_id'] += 1
record.update(nonce=config['nonce'], generation=1)
def emit(record): os.write(4, ('DST_CONTROL|' + json.dumps(record) + '\n').encode())
if scenario == 'reverse_generation': emit(dict(record, generation=2))
if scenario == 'shutdown_activity': emit(dict(record, event='shutdown_activity'))
if scenario != 'segv_before_receipt': emit(record)
if scenario in ('segv_before_receipt', 'segv_after_receipt'):
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    signal.raise_signal(signal.SIGSEGV)
if scenario == 'term_after_receipt': signal.raise_signal(signal.SIGTERM)
if scenario == 'exit_139_after_receipt': sys.exit(139)
if scenario == 'duplicate': emit(record)
if scenario == 'generation': emit(dict(record, generation=2))
if scenario == 'invalid_receipt': emit(dict(record, generation=0, event='recovery_applied'))
if scenario == 'ready': os.write(5, b'DST_Master_Ready\n')
if scenario == 'saved': os.write(5, b'DST_Saved|session/SESSION0/0000000003\n')
"#;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    room: Arc<Room>,
}

impl Fixture {
    async fn new(names: &[&str]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cluster");
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("cluster.ini"),
            "[SHARD]\nshard_enabled=true\ncluster_key=fixture\nmaster_ip=127.0.0.1\n",
        )
        .unwrap();
        for (index, name) in names.iter().enumerate() {
            let path = root.join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("server.ini"), format!("[SHARD]\nis_master={}\nid={}\nname={}\n[NETWORK]\nserver_port={}\n[STEAM]\nmaster_server_port={}\n", index == 0, index + 1, name, 11000 + index, 28000 + index)).unwrap();
            let session = format!("SESSION{index}");
            let directory = path.join("save/session").join(&session);
            fs::create_dir_all(&directory).unwrap();
            fs::write(
                path.join("save/shardindex"),
                format!(r#"return {{session_id="{session}",server={{}}}}"#),
            )
            .unwrap();
            for id in 1..=3 {
                fs::write(directory.join(format!("{id:010}")), b"native world").unwrap();
                fs::write(directory.join(format!("{id:010}.meta")), META).unwrap();
            }
            let snapshots: Vec<_> = (1..=3)
                .map(|id| {
                    json!({
                        "snapshot_id":id,"world_file":format!("session/{session}/{id:010}")
                    })
                })
                .collect();
            let record = json!({"event":"recovery_catalog", "session_id":session,
                    "latest_world_file":format!("session/{session}/0000000003"), "has_more":false,
                    "snapshots":snapshots});
            fs::write(path.join("catalog"), record.to_string()).unwrap();
            fs::write(path.join("scenario"), "ok").unwrap();
        }
        let executable = temp.path().join("native");
        crate::test_support::write_executable(&executable, FAKE);
        let room = Room::open(
            &root,
            executable,
            DriverOptions::default(),
            EventHub::default(),
            Default::default(),
        )
        .await
        .unwrap();
        Self {
            _temp: temp,
            root,
            room,
        }
    }

    fn scenario(&self, name: &str, scenario: &str) {
        fs::write(self.root.join(name).join("scenario"), scenario).unwrap();
    }

    fn fail_load(&self, names: &[&str]) {
        let failure = recovery::Failure::LoadFailure {
            shards: names
                .iter()
                .map(|name| {
                    let catalog: Value = serde_json::from_slice(
                        &fs::read(self.root.join(name).join("catalog")).unwrap(),
                    )
                    .unwrap();
                    (
                        name.to_string(),
                        recovery::FailedLoad {
                            session_id: catalog["session_id"].as_str().unwrap().into(),
                            world_file: catalog["latest_world_file"].as_str().unwrap().into(),
                        },
                    )
                })
                .collect(),
        };
        self.room
            .with_lock(|lock| recovery::observe_failure(lock, &failure))
            .unwrap();
    }

    fn confirm(&self) {
        self.fail_load(&["Master"]);
        self.fail_load(&["Master"]);
        self.room
            .with_lock(|lock| {
                lock.update_state(|state| {
                    state.insert("policy_fixture".into(), json!({"retained":true}));
                    Ok(())
                })
            })
            .unwrap();
    }

    async fn catalog(&self) -> Result<Catalogs> {
        catalog(self.room.clone(), Duration::from_secs(5)).await
    }

    async fn recover(&self) -> Result<()> {
        recover(self.room.clone(), Duration::from_secs(5), None).await
    }

    fn state(&self) -> RecoveryState {
        self.room.with_lock(|lock| recovery::load(lock)).unwrap()
    }
}

#[tokio::test]
async fn replacing_one_failed_world_invalidates_both_before_any_rollback() {
    let fixture = Fixture::new(&["Master", "Caves"]).await;
    let caves = fixture.root.join("Caves/save/session/SESSION1/0000000003");
    let master = fixture.root.join("Master/save/session/SESSION0/0000000003");
    fixture.fail_load(&["Master", "Caves"]);
    fs::write(&caves, b"fixed world!").unwrap(); // Same name and size as "native world".
    fixture.fail_load(&["Master", "Caves"]);
    assert!(matches!(fixture.state(), RecoveryState::Observed { files } if files.len() == 2));
    fixture.fail_load(&["Master", "Caves"]);
    assert!(matches!(fixture.state(), RecoveryState::Confirmed { files, .. } if files.len() == 2));

    fs::write(&caves, b"other world!").unwrap();
    fs::remove_file(&master).unwrap();
    let error = fixture.recover().await.unwrap_err();
    assert!(error.message.contains(master.to_str().unwrap()), "{error}");
    assert!(matches!(fixture.state(), RecoveryState::Confirmed { .. }));
    fs::write(&master, b"native world").unwrap();
    fixture.recover().await.unwrap();
    assert_eq!(fixture.state(), RecoveryState::Clear {});
    assert_eq!(fs::read(&caves).unwrap(), b"other world!");
    assert_eq!(fs::read(&master).unwrap(), b"native world");
    for name in ["Master", "Caves"] {
        assert!(!fixture.root.join(name).join("calls").exists());
    }
}

#[tokio::test]
async fn replacement_after_catalog_must_still_cancel_before_pinning() {
    let fixture = Fixture::new(&["Master", "Caves"]).await;
    fixture.confirm();
    let catalogs = fixture.catalog().await.unwrap();
    let world = fixture.root.join("Master/save/session/SESSION0/0000000003");
    fs::write(&world, b"fixed world!").unwrap();
    let target = fixture
        .room
        .with_lock(|lock| {
            recovery::select_target(lock, &catalogs.keys().cloned().collect(), &catalogs)
        })
        .unwrap();
    assert!(target.is_none());
    assert_eq!(fixture.state(), RecoveryState::Clear {});
    assert_eq!(fs::read(&world).unwrap(), b"fixed world!");
}

#[tokio::test]
async fn a_shard_that_failed_once_cannot_supply_the_selected_rollback_target() {
    for (both_first, repaired) in [(false, true), (true, true), (false, false), (true, false)] {
        let fixture = Fixture::new(&["Master", "Caves"]).await;
        let caves = fixture.root.join("Caves/save/session/SESSION1");
        for suffix in ["", ".meta"] {
            fs::remove_file(caves.join(format!("0000000003{suffix}"))).unwrap();
        }
        let cave_catalog = fixture.root.join("Caves/catalog");
        let mut catalog: Value = serde_json::from_slice(&fs::read(&cave_catalog).unwrap()).unwrap();
        catalog["snapshots"].as_array_mut().unwrap().pop();
        catalog["latest_world_file"] = catalog["snapshots"][1]["world_file"].clone();
        fs::write(cave_catalog, catalog.to_string()).unwrap();

        let single = ["Master"].as_slice();
        let both = ["Master", "Caves"].as_slice();
        fixture.fail_load(if both_first { both } else { single });
        let master_catalog = fixture.root.join("Master/catalog");
        let mut catalog: Value =
            serde_json::from_slice(&fs::read(&master_catalog).unwrap()).unwrap();
        catalog["latest_world_file"] = json!("save/session/SESSION0/0000000003");
        fs::write(master_catalog, catalog.to_string()).unwrap();
        fixture.fail_load(if both_first { single } else { both });
        assert!(
            matches!(fixture.state(), RecoveryState::Confirmed {files, rollback_before: 3} if files.len() == 2)
        );

        let cave_world = caves.join("0000000002");
        if repaired {
            fs::write(&cave_world, b"fixed world!").unwrap();
            fixture.recover().await.unwrap();
            assert_eq!(fixture.state(), RecoveryState::Clear {});
            assert_eq!(fs::read(cave_world).unwrap(), b"fixed world!");
            assert!(!fixture.root.join("Master/calls").exists());
        } else {
            let error = fixture.recover().await.unwrap_err();
            assert!(
                error.message.contains(cave_world.to_str().unwrap()),
                "{error}"
            );
            assert!(matches!(fixture.state(), RecoveryState::Confirmed { .. }));
            assert!(!fixture.root.join("Master/applied").exists());
            assert!(!fixture.root.join("Caves/applied").exists());
        }
    }
}

#[tokio::test]
async fn requires_exactly_one_control_frame_and_no_world_activity() {
    let fixture = Fixture::new(&["Master"]).await;
    for scenario in [
        "empty",
        "segv_before_receipt",
        "duplicate",
        "generation",
        "reverse_generation",
        "shutdown_activity",
        "invalid_receipt",
        "ready",
        "saved",
    ] {
        fixture.scenario("Master", scenario);
        let error = fixture.catalog().await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Protocol, "{scenario}");
        assert_eq!(error.details()["reason"], "invalid_evidence", "{scenario}");
    }
    for scenario in ["term_after_receipt", "exit_139_after_receipt"] {
        fixture.scenario("Master", scenario);
        let error = fixture.catalog().await.unwrap_err();
        assert_eq!(error.details()["reason"], "unclean_exit", "{scenario}");
    }
}

#[tokio::test]
async fn native_refusals_preserve_repair_reasons_and_cannot_signal_shutdown() {
    let fixture = Fixture::new(&["Master"]).await;
    for (reason, expected, repair) in [
        ("missing_session", "missing_session", true),
        ("fixture refusal", "native_recovery_failed", false),
        ("shutdown", "native_recovery_failed", false),
    ] {
        let record = json!({"event":"recovery_failed", "error":reason});
        fs::write(fixture.root.join("Master/catalog"), record.to_string()).unwrap();
        let error = fixture.catalog().await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(error.details(), json!({"shard":"Master","reason":expected}));
        assert_eq!(error.requires_repair(), repair);
        assert!(!error.is_shutdown());
    }
}

#[tokio::test]
async fn missing_world_file_field_cannot_move_recovery_to_an_older_snapshot() {
    let fixture = Fixture::new(&["Master"]).await;
    fixture.confirm();
    let path = fixture.root.join("Master/catalog");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["snapshots"][1] = json!({"snapshot_id":2});
    fs::write(&path, record.to_string()).unwrap();
    let error = fixture.recover().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Protocol);
    assert_eq!(error.details()["reason"], "invalid_catalog");
    assert!(matches!(fixture.state(), RecoveryState::Confirmed { .. }));
    assert!(!fixture.root.join("Master/applied").exists());

    record["snapshots"][1]["world_file"] = Value::Null;
    fs::write(path, record.to_string()).unwrap();
    assert!(
        fixture.catalog().await.unwrap()["Master"].snapshots[1]
            .world_file
            .is_none()
    );
}

#[tokio::test]
async fn snapshot_zero_is_only_a_catalog_placeholder() {
    let fixture = Fixture::new(&["Master"]).await;
    fixture.confirm();
    let path = fixture.root.join("Master/catalog");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["snapshots"] = json!([record["snapshots"][2], {"snapshot_id":0,"world_file":null}]);
    fs::write(&path, record.to_string()).unwrap();
    let catalogs = fixture.catalog().await.unwrap();
    let placeholder = &catalogs["Master"].snapshots[1];
    assert_eq!(placeholder.snapshot_id, 0);
    assert!(placeholder.world_file.is_none());

    let error = fixture.recover().await.unwrap_err();
    assert!(
        error.message.contains("no earlier complete snapshot"),
        "{error}"
    );
    assert!(!fixture.root.join("Master/applied").exists());

    for file in ["session/SESSION0/0000000000", "session/SESSION0/0000000001"] {
        record["snapshots"][1]["world_file"] = json!(file);
        fs::write(&path, record.to_string()).unwrap();
        assert_eq!(
            fixture.catalog().await.unwrap_err().code,
            ErrorCode::Protocol
        );
    }
}

#[tokio::test]
async fn catalog_accepts_extra_snapshot_fields_but_rejects_positional_arrays() {
    let fixture = Fixture::new(&["Master"]).await;
    let path = fixture.root.join("Master/catalog");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["snapshots"][0]["extra"] = json!(true);
    fs::write(&path, record.to_string()).unwrap();
    let catalogs = fixture.catalog().await.unwrap();
    assert_eq!(catalogs["Master"].snapshots[0].snapshot_id, 1);

    record["snapshots"][0] = json!([1, "session/SESSION0/0000000001"]);
    fs::write(path, record.to_string()).unwrap();
    let error = fixture.catalog().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Protocol);
    assert_eq!(error.details()["reason"], "invalid_catalog");
    assert!(error.requires_repair());
}

#[tokio::test]
async fn reads_native_catalog_without_metadata_and_rejects_unsafe_evidence() {
    let fixture = Fixture::new(&["Master", "Caves"]).await;
    fixture.scenario("Master", "segv_after_receipt");
    fs::remove_file(
        fixture
            .root
            .join("Caves/save/session/SESSION1/0000000001.meta"),
    )
    .unwrap();
    let catalogs = fixture.catalog().await.unwrap();
    assert_eq!(catalogs.len(), 2);
    assert_eq!(catalogs["Master"].snapshots[0].snapshot_id, 1);
    assert_eq!(
        catalogs["Caves"].snapshots[0].world_file.as_deref(),
        Some("session/SESSION1/0000000001")
    );
    let native_catalog = fixture.root.join("Master/catalog");
    let original = fs::read(&native_catalog).unwrap();
    for (field, reason) in [
        ("has_more", "invalid_catalog"),
        ("session_id", "missing_session"),
        ("latest_world_file", "missing_latest"),
        ("snapshots", "invalid_catalog"),
    ] {
        let mut invalid: Value = serde_json::from_slice(&original).unwrap();
        invalid[field] = Value::Null;
        fs::write(&native_catalog, invalid.to_string()).unwrap();
        let error = fixture.catalog().await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Protocol);
        assert_eq!(error.details()["reason"], reason, "{field}");
        assert!(error.requires_repair());
    }
    let mut duplicate: Value = serde_json::from_slice(&original).unwrap();
    duplicate["snapshots"][1]["world_file"] = duplicate["snapshots"][0]["world_file"].clone();
    fs::write(&native_catalog, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    let error = fixture.catalog().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Protocol);
    assert_eq!(
        error.details(),
        json!({"reason":"invalid_catalog","shard":"Master"})
    );
    fs::write(native_catalog, original).unwrap();
    let world = fixture.root.join("Master/save/session/SESSION0/0000000002");
    fs::remove_file(&world).unwrap();
    symlink("0000000001", &world).unwrap();
    let catalogs = fixture.catalog().await.unwrap();
    assert!(catalogs["Master"].snapshots[1].world_file.is_none());
    fixture.confirm();
    let error = fixture
        .room
        .with_lock(|lock| {
            recovery::select_target(lock, &catalogs.keys().cloned().collect(), &catalogs)
        })
        .unwrap_err();
    assert!(error.message.contains("regular file"));
    fs::remove_file(&world).unwrap();
    fs::write(world.with_file_name("0000000003"), b"").unwrap();
    let error = fixture.catalog().await.unwrap_err();
    assert!(error.message.contains("empty world snapshot"));
}

#[tokio::test]
async fn interrupted_preparation_rechecks_the_fixed_target_before_starting() {
    let fixture = Fixture::new(&["Master", "Caves"]).await;
    fixture.confirm();
    let catalogs = fixture.catalog().await.unwrap();
    let target = fixture
        .room
        .with_lock(|lock| {
            recovery::select_target(lock, &catalogs.keys().cloned().collect(), &catalogs)
        })
        .unwrap()
        .unwrap();
    let cave_file = fixture.root.join("Caves/save/session/SESSION1/0000000002");
    for missing in [false, true] {
        if missing {
            fs::remove_file(&cave_file).unwrap();
        } else {
            fs::write(&cave_file, b"").unwrap();
        }
        let error = fixture.recover().await.unwrap_err();
        assert_eq!(
            error.details(),
            json!({"shard":"Caves","reason":"missing_world_file"})
        );
        assert!(!fixture.root.join("Master/applied").exists());
        assert!(!fixture.root.join("Caves/applied").exists());
    }
    fs::write(&cave_file, b"native world").unwrap();
    fixture.scenario("Master", "segv_after_receipt");
    fixture.scenario("Caves", "refuse_apply");
    assert!(fixture.recover().await.is_err());
    assert_eq!(
        fixture.state(),
        RecoveryState::Pinned {
            target: target.clone()
        }
    );
    let player = fixture.root.join("Master/save/session/SESSION0/player");
    fs::create_dir(&player).unwrap();
    fs::write(player.join("0000000002"), b"new progress").unwrap();
    assert!(
        fixture
            .recover()
            .await
            .unwrap_err()
            .message
            .contains("progress")
    );
    assert!(!fixture.root.join("Caves/applied").exists());
    fs::remove_dir_all(player).unwrap();
    fixture.scenario("Caves", "wrong_receipt");
    let error = fixture.recover().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Protocol);
    assert_eq!(
        error.details(),
        json!({"shard":"Caves","reason":"invalid_evidence"})
    );
    assert_eq!(fixture.state(), RecoveryState::Pinned { target });
    fixture.scenario("Caves", "ok");
    fixture.recover().await.unwrap();
    assert_eq!(
        fixture.state(),
        RecoveryState::Used {
            shards: BTreeSet::from(["Master".into(), "Caves".into()])
        }
    );
    let calls = fs::read_to_string(fixture.root.join("Master/calls")).unwrap();
    assert_eq!(calls.lines().filter(|&mode| mode == "apply").count(), 1);
    fixture
        .room
        .with_lock(|lock| {
            assert_eq!(lock.read_state()?["policy_fixture"]["retained"], true);
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn verifies_player_files_even_after_a_valid_native_receipt() {
    let fixture = Fixture::new(&["Master", "Caves"]).await;
    fixture.confirm();
    let player = fixture.root.join("Master/save/session/SESSION0/player");
    fs::create_dir(&player).unwrap();
    fs::write(player.join("0000000003"), "player save").unwrap();
    fixture.scenario("Master", "retain_player");
    assert!(
        fixture
            .recover()
            .await
            .unwrap_err()
            .message
            .contains("expected rollback result")
    );
    assert!(matches!(fixture.state(), RecoveryState::Pinned { .. }));
    assert!(!fixture.root.join("Caves/applied").exists());
    assert!(
        fixture
            .recover()
            .await
            .unwrap_err()
            .message
            .contains("recorded rollback")
    );
}

#[tokio::test]
async fn every_native_load_gets_its_own_timeout_and_catalog_is_read_once() {
    let fixture = Fixture::new(&["Master", "Caves"]).await;
    fixture.confirm();
    for name in ["Master", "Caves"] {
        fs::write(fixture.root.join(name).join("hold-catalog"), "").unwrap();
    }
    let room = fixture.room.clone();
    let worker = tokio::spawn(async move { recover(room, Duration::from_secs(120), None).await });
    for name in ["Master", "Caves"] {
        let directory = fixture.root.join(name);
        tokio::time::timeout(Duration::from_secs(3), async {
            while !directory.join("waiting-catalog").exists() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(85)).await;
        tokio::time::resume();
        fs::remove_file(directory.join("hold-catalog")).unwrap();
    }
    worker.await.unwrap().unwrap();
    for name in ["Master", "Caves"] {
        assert_eq!(
            fs::read_to_string(fixture.root.join(name).join("calls")).unwrap(),
            "catalog\napply\n"
        );
    }
}

#[tokio::test]
async fn cancellation_and_timeout_reap_native_before_releasing_room() {
    let fixture = Fixture::new(&["Master"]).await;
    fixture.scenario("Master", "sleep");
    let room = fixture.room.clone();
    let task = tokio::spawn(async move { catalog(room, Duration::from_secs(20)).await });
    let pid_path = fixture.root.join("Master/pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pid_path.exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let pid: u32 = fs::read_to_string(&pid_path).unwrap().parse().unwrap();
    assert!(matches!(
        fixture.room.while_stopped().await,
        Err(Error {
            code: ErrorCode::Busy,
            ..
        })
    ));
    task.abort();
    let _ = task.await;
    loop {
        if let Ok(guard) = fixture.room.while_stopped().await {
            assert!(!Path::new(&format!("/proc/{pid}")).exists());
            drop(guard);
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    fs::remove_file(&pid_path).unwrap();
    let error = catalog(fixture.room.clone(), Duration::from_millis(100))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    if pid_path.exists() {
        let pid: u32 = fs::read_to_string(pid_path).unwrap().parse().unwrap();
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }
    fixture.room.while_stopped().await.unwrap();
}

#[tokio::test]
async fn service_handoff_cancels_the_current_preloader_before_another_shard_can_launch() {
    let fixture = Fixture::new(&["Master", "Caves"]).await;
    fixture.scenario("Master", "sleep");
    let room = fixture.room.clone();
    let catalog = tokio::spawn(async move { catalog(room, Duration::from_secs(20)).await });
    let pid_path = fixture.root.join("Master/pid");
    tokio::time::timeout(Duration::from_secs(3), async {
        while !pid_path.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let pid: i32 = fs::read_to_string(pid_path).unwrap().parse().unwrap();
    let mut deadlines = crate::room::ShutdownDeadlines::new(Instant::now());
    deadlines.handoff = Instant::now() + Duration::from_millis(100);
    fixture.room.begin_service_shutdown(deadlines);
    let context = crate::operation::OperationContext::new(
        crate::operation::Source::Signal,
        crate::operation::Layer::Policy,
        None,
    );
    tokio::time::timeout(
        Duration::from_secs(3),
        fixture.room.shutdown_service(deadlines, &context),
    )
    .await
    .unwrap()
    .unwrap();
    let error = catalog.await.unwrap().unwrap_err();
    assert_eq!(error.code, ErrorCode::Unknown);
    assert!(error.is_shutdown());
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert!(!fixture.root.join("Caves/pid").exists());
    assert!(!fixture.root.join("Caves/dst_server_driver.json").exists());
    assert!(!fixture.room.requires_container_restart());
}

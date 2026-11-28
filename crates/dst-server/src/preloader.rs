//! Native snapshot inspection and fixed-target recovery while the whole room is stopped.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::ensure;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout_at};

use crate::configuration::{self, Cluster};
use crate::driver::{DriverOptions, DriverState, TelemetryProfile};
use crate::files::RoomLock;
use crate::model::{Error, ErrorCode, Result};
use crate::recovery::{
    self, Catalog, Catalogs, FixedTarget, RecoveryErrorReason as Reason, Snapshot, native_path,
};
use crate::room::{Room, StoppedOperation};

/// A cancelled caller stops waiting; native children are killed, reaped and drained
/// before the background owner releases the room's mutation permit.
pub async fn catalog(room: Arc<Room>, duration: Duration) -> Result<Catalogs> {
    let stopped = room.while_stopped().await?;
    let deadline = deadline(duration)?;
    let (cancel, mut cancelled) = oneshot::channel();
    let (reply, receive) = oneshot::channel();
    tokio::spawn(async move {
        let result = catalog_stopped(&stopped, deadline, &mut cancelled).await;
        drop(stopped);
        if let Err(Err(error)) = reply.send(result) {
            eprintln!("native catalog cleanup: {error}");
        }
    });
    let _cancel = cancel;
    receive
        .await
        .map_err(|_| Error::new(ErrorCode::Internal, "native catalog worker stopped"))?
}

/// Every mutation uses the persisted target; interrupted preparation rechecks all shards.
pub async fn apply(room: Arc<Room>, target: FixedTarget, duration: Duration) -> Result<()> {
    let stopped = room.while_stopped().await?;
    let deadline = deadline(duration)?;
    let (cancel, mut cancelled) = oneshot::channel();
    let (reply, receive) = oneshot::channel();
    tokio::spawn(async move {
        let result = apply_stopped(&stopped, target, deadline, &mut cancelled).await;
        drop(stopped);
        if let Err(Err(error)) = reply.send(result) {
            eprintln!("native recovery cleanup: {error}");
        }
    });
    let _cancel = cancel;
    receive
        .await
        .map_err(|_| Error::new(ErrorCode::Internal, "native recovery worker stopped"))?
}

fn deadline(duration: Duration) -> Result<Instant> {
    if duration.is_zero() {
        return Err(Error::invalid(
            "timeout",
            "preloader timeout must be positive",
        ));
    }
    Instant::now()
        .checked_add(duration)
        .ok_or_else(|| Error::invalid("timeout", "preloader timeout is too large"))
}

async fn catalog_stopped(
    stopped: &StoppedOperation,
    deadline: Instant,
    cancelled: &mut oneshot::Receiver<()>,
) -> Result<Catalogs> {
    let cluster = stopped.with_lock(|lock| Ok(configuration::launch_topology(lock)?))?;
    let mut catalogs = Catalogs::new();
    for shard in &cluster.shards {
        let record = native(
            stopped,
            &cluster,
            &shard.name,
            json!({"mode":"catalog"}),
            deadline,
            cancelled,
        )
        .await?;
        let catalog = stopped.with_lock(|lock| parse_catalog(lock, &shard.name, &record))?;
        catalogs.insert(shard.name.clone(), catalog);
    }
    Ok(catalogs)
}

async fn apply_stopped(
    stopped: &StoppedOperation,
    target: FixedTarget,
    deadline: Instant,
    cancelled: &mut oneshot::Receiver<()>,
) -> Result<()> {
    let cluster = stopped.with_lock(|lock| Ok(configuration::launch_topology(lock)?))?;
    stopped.with_lock(|lock| {
        let state = recovery::load(lock)?;
        ensure!(
            !state.used && state.target.as_ref() == Some(&target),
            "requested recovery target differs from the persisted target"
        );
        let expected: BTreeSet<_> = cluster
            .shards
            .iter()
            .map(|shard| shard.name.as_str())
            .collect();
        ensure!(
            expected == target.shards.keys().map(String::as_str).collect(),
            "persisted recovery target differs from native shard topology"
        );
        for (shard, saved) in &target.shards {
            recovery::require_target_file(lock, shard, &saved.session_id, &saved.world_file)?;
        }
        Ok(())
    })?;
    let catalogs = catalog_stopped(stopped, deadline, cancelled).await?;
    let pending = recovery::replay_shards(&target, &catalogs)
        .map_err(|error| Error::invalid("recovery", error.to_string()))?;
    for shard in cluster
        .shards
        .iter()
        .filter(|shard| pending.contains(&shard.name))
    {
        let saved = &target.shards[&shard.name];
        let original = &target.original[&shard.name];
        let record = native(
            stopped,
            &cluster,
            &shard.name,
            json!({
                "mode":"apply", "session_id":saved.session_id,
                "snapshot_id":saved.snapshot_id, "world_file":saved.world_file,
                "original_id":original.snapshot_id, "original_file":original.world_file,
            }),
            deadline,
            cancelled,
        )
        .await?;
        if record["event"] != "recovery_applied"
            || record["session_id"].as_str() != Some(&saved.session_id)
            || record["snapshot_id"].as_u64() != Some(saved.snapshot_id)
            || record["world_file"].as_str() != Some(&saved.world_file)
            || !record["changed"].is_boolean()
        {
            return Err(Error::new(
                ErrorCode::Protocol,
                "native recovery receipt differs from the persisted target",
            )
            .with_details(json!({"shard":shard.name, "reason":Reason::InvalidEvidence})));
        }
    }
    stopped.record_prepared()
}

async fn native(
    stopped: &StoppedOperation,
    cluster: &Cluster,
    shard: &str,
    request: Value,
    deadline: Instant,
    cancelled: &mut oneshot::Receiver<()>,
) -> Result<Value> {
    stopped.check_interrupted()?;
    if !matches!(
        cancelled.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ) {
        return Err(Error::shutdown(ErrorCode::Unknown));
    }
    if Instant::now() >= deadline {
        return Err(Error::new(
            ErrorCode::Timeout,
            "native preloader deadline expired",
        ));
    }
    let options = DriverOptions {
        profile: TelemetryProfile::Off,
        control: json!({"recovery":request}),
        extra_args: vec!["-skip_update_server_mods".into(), "-offline".into()],
    };
    let command = request["mode"].clone();
    let nonce = stopped.with_lock(|lock| options.save(lock, [shard]))?;
    let driver = stopped.spawn_driver(cluster, shard, &nonce, options.extra_args)?;
    let outcome = tokio::select! {
        result = timeout_at(deadline, driver.wait()) => match result {
            Ok(Ok(exit)) => {
                if exit.status.success() && !exit.forced && exit.output_drained && exit.protocol_error.is_none() {
                    validate_result(&driver.snapshot())
                } else {
                    Err(Error::new(ErrorCode::Transport, "native preloader did not exit cleanly").with_details(json!({"shard":shard,"reason":Reason::UncleanExit,"returncode":exit.returncode(),"forced":exit.forced,"output_drained":exit.output_drained})))
                }
            },
            Ok(Err(error)) => Err(Error::new(ErrorCode::Transport, error.to_string())),
            Err(_) => Err(Error::new(ErrorCode::Timeout, "native preloader deadline expired")),
        },
        _ = cancelled => Err(Error::shutdown(ErrorCode::Unknown)),
        _ = stopped.interrupted() => Err(Error::shutdown(ErrorCode::Unknown)),
    };
    // Driver owns its process supervisor. Always await it here before releasing the
    // stopped-operation guard, including on timeout or cancellation.
    let cleanup = driver.kill().await;
    if let Err(error) = &outcome {
        let state = driver.snapshot();
        stopped.record_native_error(shard, &command, error, state.exit.as_ref());
    }
    match (outcome, cleanup) {
        (result, Ok(_)) => result,
        (Ok(_), Err(cleanup)) => Err(Error::new(
            ErrorCode::Transport,
            format!("native preloader cleanup failed: {cleanup}"),
        )),
        (Err(mut error), Err(cleanup)) => {
            error.message = format!(
                "{}; native preloader cleanup failed: {cleanup}",
                error.message
            );
            error.details["cleanup_failed"] = Value::Bool(true);
            Err(error)
        }
    }
}

fn validate_result(state: &DriverState) -> Result<Value> {
    let valid = state.failure.is_none()
        && !state.native_ready
        && !state.ready
        && state.health.is_none()
        && state.last_native_save.is_none()
        && state.generation_changes == 0
        && state.control_count == 1;
    let Some(record) = state.last_control.as_ref().filter(|_| valid) else {
        return Err(Error::new(
            ErrorCode::Protocol,
            "native preloader loaded a world, changed generation, or produced invalid evidence",
        )
        .with_details(json!({"shard":state.shard, "reason":Reason::InvalidEvidence})));
    };
    if record["event"] == "recovery_failed" {
        let reason: Reason =
            serde_json::from_value(record["error"].clone()).unwrap_or(Reason::NativeRecoveryFailed);
        return Err(
            Error::new(ErrorCode::Conflict, "native recovery refused the request")
                .with_details(json!({"shard":state.shard,"reason":reason})),
        );
    }
    if !matches!(
        record["event"].as_str(),
        Some("recovery_catalog" | "recovery_applied")
    ) || record["nonce"] != state.nonce
        || record["generation"].as_u64() != state.generation
    {
        return Err(Error::new(
            ErrorCode::Protocol,
            "native preloader returned invalid control evidence",
        )
        .with_details(json!({"shard":state.shard, "reason":Reason::InvalidEvidence})));
    }
    Ok(record.clone())
}

fn parse_catalog(lock: &RoomLock, shard: &str, record: &Value) -> anyhow::Result<Catalog> {
    let invalid = |reason: Reason, message: &str| {
        Error::new(ErrorCode::Protocol, message)
            .with_details(json!({"reason":reason, "shard":shard}))
    };
    ensure!(
        record["event"] == "recovery_catalog" && record["has_more"].is_boolean(),
        invalid(
            Reason::InvalidCatalog,
            "native preloader did not return a snapshot catalog"
        )
    );
    let session = record["session_id"]
        .as_str()
        .filter(|value| valid_text(value, 128))
        .ok_or_else(|| {
            invalid(
                Reason::MissingSession,
                "native catalog has no valid session",
            )
        })?;
    let latest = record["latest_world_file"].as_str().ok_or_else(|| {
        invalid(
            Reason::MissingLatest,
            "native catalog has no latest world file",
        )
    })?;
    let path = |file: &str| {
        native_path(shard, session, file)
            .map_err(|error| invalid(Reason::InvalidPath, &error.to_string()))
    };
    path(latest)?;
    let mut has_latest = false;
    let mut snapshots: Vec<Snapshot> = serde_json::from_value(record["snapshots"].clone())
        .map_err(|_| invalid(Reason::InvalidCatalog, "invalid native snapshot entries"))?;
    let mut ids = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for snapshot in &mut snapshots {
        ensure!(
            snapshot.snapshot_id > 0
                && snapshot.snapshot_id <= crate::lua::MAX_SAFE_INTEGER as u64
                && ids.insert(snapshot.snapshot_id),
            invalid(
                Reason::InvalidCatalog,
                "invalid or duplicate native snapshot identity"
            )
        );
        if let Some(file) = &snapshot.world_file {
            let world = path(file)?;
            let usable = recovery::nonempty_world_file(lock, &world);
            ensure!(
                paths.insert(world),
                invalid(Reason::InvalidCatalog, "duplicate native world file")
            );
            if file == latest {
                ensure!(
                    usable,
                    invalid(
                        Reason::MissingWorldFile,
                        "latest native world file is missing, unreadable or empty"
                    )
                );
                has_latest = true;
            } else if !usable {
                snapshot.world_file = None;
            }
        }
    }
    ensure!(
        has_latest,
        invalid(
            Reason::MissingLatest,
            "native latest world file is absent from its catalog"
        )
    );
    Ok(Catalog {
        session_id: session.into(),
        latest_world_file: latest.into(),
        snapshots,
    })
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        recovery::{RecoveryState, SavedShard},
        rpc::EventHub,
    };
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        path::{Path, PathBuf},
    };

    const META: &str = "return { clock={ cycles=2, segs={day=10,dusk=4,night=2}, phase=\"day\", totaltimeinphase=300, remainingtimeinphase=150 } }\0";
    const FAKE: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, sys, time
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
if scenario == 'sleep':
    time.sleep(30)
    sys.exit(0)
if scenario == 'empty': sys.exit(0)
if scenario in ('shutdown_refusal','refuse') or (scenario == 'refuse_apply' and request['mode'] == 'apply'): record = {'event':'recovery_failed', 'error':'shutdown' if scenario == 'shutdown_refusal' else 'fixture refusal'}
elif request['mode'] == 'catalog':
    record = json.loads((directory / 'catalog').read_text())
else:
    catalog = json.loads((directory / 'catalog').read_text())
    assert request['original_file'] == catalog['latest_world_file']
    catalog['latest_world_file'] = request['world_file']
    catalog['snapshots'] = [s for s in catalog['snapshots'] if s['snapshot_id'] <= request['snapshot_id']]
    (directory / 'catalog').write_text(json.dumps(catalog))
    changed = not (directory / 'applied').exists()
    (directory / 'applied').write_text(str(request['snapshot_id']))
    record = dict(request, event='recovery_applied', changed=changed)
    if scenario == 'wrong_receipt': record['snapshot_id'] += 1
record.update(nonce=config['nonce'], generation=1)
def emit(record): os.write(4, ('DST_CONTROL|' + json.dumps(record) + '\n').encode())
emit(record)
if scenario == 'duplicate': emit(record)
if scenario == 'generation':
    record['generation'] = 2
    emit(record)
if scenario == 'ready': os.write(5, b'DST_Master_Ready\n')
"#;

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        room: Arc<Room>,
    }

    impl Fixture {
        fn new(names: &[&str]) -> Self {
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
            fs::write(&executable, FAKE).unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            let room = Room::open(
                &root,
                executable,
                DriverOptions::default(),
                EventHub::default(),
                Default::default(),
            )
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

        fn fix_target(&self, catalogs: &Catalogs) -> FixedTarget {
            let target = FixedTarget {
                snapshot_id: 1,
                shards: catalogs
                    .iter()
                    .map(|(name, catalog)| {
                        let snapshot = &catalog.snapshots[0];
                        (
                            name.clone(),
                            SavedShard {
                                session_id: catalog.session_id.clone(),
                                snapshot_id: snapshot.snapshot_id,
                                world_file: snapshot.world_file.clone().unwrap(),
                            },
                        )
                    })
                    .collect(),
                original: catalogs
                    .iter()
                    .map(|(name, catalog)| {
                        (
                            name.clone(),
                            SavedShard {
                                session_id: catalog.session_id.clone(),
                                snapshot_id: 3,
                                world_file: catalog.latest_world_file.clone(),
                            },
                        )
                    })
                    .collect(),
            };
            self.room
                .with_lock(|lock| {
                    lock.update_state(|state| {
                        state.insert(
                            "recovery".into(),
                            serde_json::to_value(RecoveryState {
                                confirmed: true,
                                failed: target
                                    .original
                                    .iter()
                                    .map(|(name, original)| {
                                        (
                                            name.clone(),
                                            recovery::FailedLoad {
                                                session_id: original.session_id.clone(),
                                                world_file: original.world_file.clone(),
                                            },
                                        )
                                    })
                                    .collect(),
                                target: Some(target.clone()),
                                ..Default::default()
                            })?,
                        );
                        state.insert("policy_fixture".into(), json!({"retained":true}));
                        Ok(())
                    })
                })
                .unwrap();
            target
        }
    }

    #[tokio::test]
    async fn reads_native_catalog_without_metadata_and_rejects_unsafe_evidence() {
        let fixture = Fixture::new(&["Master", "Caves"]);
        fs::remove_file(
            fixture
                .root
                .join("Caves/save/session/SESSION1/0000000001.meta"),
        )
        .unwrap();
        let catalogs = catalog(fixture.room.clone(), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(catalogs.len(), 2);
        assert_eq!(catalogs["Master"].snapshots[0].snapshot_id, 1);
        assert_eq!(
            catalogs["Caves"].snapshots[0].world_file.as_deref(),
            Some("session/SESSION1/0000000001")
        );
        for scenario in [
            "empty",
            "duplicate",
            "generation",
            "ready",
            "refuse",
            "shutdown_refusal",
        ] {
            fixture.scenario("Master", scenario);
            let error = catalog(fixture.room.clone(), Duration::from_secs(5))
                .await
                .unwrap_err();
            assert!(!error.is_shutdown(), "{scenario}");
        }
        fixture.scenario("Master", "ok");
        let native_catalog = fixture.root.join("Master/catalog");
        let original = fs::read(&native_catalog).unwrap();
        let mut duplicate: Value = serde_json::from_slice(&original).unwrap();
        duplicate["snapshots"][1]["world_file"] = duplicate["snapshots"][0]["world_file"].clone();
        fs::write(&native_catalog, serde_json::to_vec(&duplicate).unwrap()).unwrap();
        let error = catalog(fixture.room.clone(), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Protocol);
        assert_eq!(
            error.details,
            json!({"reason":"invalid_catalog","shard":"Master"})
        );
        fs::write(native_catalog, original).unwrap();
        let world = fixture.root.join("Master/save/session/SESSION0/0000000002");
        fs::remove_file(&world).unwrap();
        symlink("0000000001", &world).unwrap();
        let catalogs = catalog(fixture.room.clone(), Duration::from_secs(5))
            .await
            .unwrap();
        assert!(catalogs["Master"].snapshots[1].world_file.is_none());
        let current = &catalogs["Master"];
        let failed = recovery::FailedLoad {
            session_id: current.session_id.clone(),
            world_file: current.latest_world_file.clone(),
        };
        let target = fixture
            .room
            .with_lock(|lock| {
                let failure = recovery::Failure::LoadFailure {
                    shards: [("Master".into(), failed)].into(),
                };
                recovery::observe_failure(lock, &failure)?;
                recovery::observe_failure(lock, &failure)?;
                recovery::select_target(lock, &catalogs.keys().cloned().collect(), &catalogs)
            })
            .unwrap();
        assert_eq!(target.snapshot_id, 1);
        fs::write(world.with_file_name("0000000003"), b"").unwrap();
        let error = catalog(fixture.room.clone(), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(error.details["reason"], "missing_world_file");
    }

    #[tokio::test]
    async fn interrupted_preparation_rechecks_the_fixed_target_before_starting() {
        let fixture = Fixture::new(&["Master", "Caves"]);
        let catalogs = catalog(fixture.room.clone(), Duration::from_secs(5))
            .await
            .unwrap();
        let target = fixture.fix_target(&catalogs);
        let cave_file = fixture.root.join("Caves/save/session/SESSION1/0000000001");
        fs::write(&cave_file, b"").unwrap();
        let unusable = catalog(fixture.room.clone(), Duration::from_secs(5))
            .await
            .unwrap();
        assert!(unusable["Caves"].snapshots[0].world_file.is_none());
        for missing in [false, true] {
            if missing {
                fs::remove_file(&cave_file).unwrap();
            }
            let error = apply(fixture.room.clone(), target.clone(), Duration::from_secs(5))
                .await
                .unwrap_err();
            assert_eq!(
                error.details,
                json!({"shard":"Caves","reason":"missing_world_file"})
            );
            assert!(!fixture.root.join("Master/applied").exists());
            assert!(!fixture.root.join("Caves/applied").exists());
        }
        fs::write(&cave_file, b"native world").unwrap();
        fixture.scenario("Caves", "refuse_apply");
        assert!(
            apply(fixture.room.clone(), target.clone(), Duration::from_secs(5))
                .await
                .is_err()
        );
        let state = fixture.room.with_lock(|lock| recovery::load(lock)).unwrap();
        let partial = state.target.unwrap();
        assert_eq!(partial.shards, target.shards);
        fixture.scenario("Caves", "wrong_receipt");
        assert!(
            apply(
                fixture.room.clone(),
                partial.clone(),
                Duration::from_secs(5)
            )
            .await
            .is_err()
        );
        assert_eq!(
            fixture
                .room
                .with_lock(|lock| recovery::load(lock))
                .unwrap()
                .target,
            Some(partial.clone())
        );
        fixture.scenario("Caves", "ok");
        apply(
            fixture.room.clone(),
            partial.clone(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let completed = fixture.room.with_lock(|lock| recovery::load(lock)).unwrap();
        assert!(completed.used && completed.target.is_none());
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
    async fn cancellation_and_timeout_reap_native_before_releasing_room() {
        let fixture = Fixture::new(&["Master"]);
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
        let fixture = Fixture::new(&["Master", "Caves"]);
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
}

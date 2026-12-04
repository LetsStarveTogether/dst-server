use super::*;
use std::fs;

fn sleeping_game(tmp: &tempfile::TempDir) -> Result<(NativeJob, PathBuf)> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let install = tmp.path().join("install");
    let binary = install.join(crate::mods::EXECUTABLE);
    fs::create_dir_all(binary.parent().unwrap())?;
    fs::write(
        &binary,
        b"#!/bin/sh\nprintf '%s\\n%s\\n' \"$$\" \"$2\" > witness\nexec sleep 120\n",
    )?;
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
    let witness = install.join("bin64/witness");
    fs::write(&witness, [])?;
    fs::write(install.join("version.txt"), "1")?;
    let bundles = install.join("data/databundles");
    fs::create_dir_all(&bundles)?;
    let mut zip = zip::ZipWriter::new(fs::File::create(bundles.join("scripts.zip"))?);
    for (name, code) in [
        (
            "scripts/main.lua",
            b"require('globalvariableoverrides')\n".as_slice(),
        ),
        (
            crate::scripts::ENTRYPOINT,
            crate::scripts::ORIGINAL_ENTRYPOINT,
        ),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(code)?;
    }
    zip.finish()?;
    let source = tmp.path().join("source");
    fs::create_dir_all(source.join("Master"))?;
    fs::write(source.join("cluster.ini"), "[SHARD]\nshard_enabled=false\n")?;
    fs::write(
        source.join("Master/server.ini"),
        "[SHARD]\nis_master=true\n",
    )?;
    Ok((NativeJob::new(source, install), witness))
}

#[test]
fn a_private_save_preserves_the_playable_rooms_empty_pause_setting() -> Result<()> {
    fn pause(room: &Path) -> Result<Option<String>> {
        Ok(RoomReader::open(room)?
            .read_ini("cluster.ini")?
            .get("gameplay")
            .and_then(|section| section.get("pause_when_empty"))
            .cloned())
    }
    for original in [None, Some("true"), Some("false")] {
        let tmp = tempfile::tempdir()?;
        let (mut job, _) = sleeping_game(&tmp)?;
        let config = job.source.join("cluster.ini");
        let mut contents = fs::read_to_string(&config)?;
        if let Some(value) = original {
            contents.push_str(&format!("[GAMEPLAY]\npause_when_empty={value}\n"));
            fs::write(&config, &contents)?;
        }
        let frozen = prepare::freeze(&job)?;
        for stage in [NativeStage::AtGeneration, NativeStage::AfterStartup] {
            job.stage = stage;
            let (_private_room, prepared) = prepare::prepare(&frozen, &job)?;
            let private = pause(&prepared.cluster.directory)?;
            let during = if stage == NativeStage::AfterStartup {
                Some("false")
            } else {
                original
            };
            assert_eq!(private.as_deref(), during);
            assert_eq!(prepared.auto_pause_overridden_for_save, during != original);
            let output = tmp.path().join(format!("{stage:?}"));
            prepare::publish_room(&prepared, &frozen, &output)?;
            assert_eq!(pause(&output)?.as_deref(), original);
        }
        assert_eq!(fs::read_to_string(config)?, contents);
    }
    Ok(())
}

#[tokio::test]
async fn a_timed_out_input_allows_the_next_seed_to_prepare_again() -> Result<()> {
    use std::num::NonZeroUsize;
    let temp = tempfile::tempdir()?;
    let (mut expired, _) = sleeping_game(&temp)?;
    let mut next = expired.clone();
    expired.timeout = Duration::ZERO;
    next.seeds.insert("not-in-the-config".into(), 12346);
    let mut batch = crate::worldgen_batch::generate_many(
        NonZeroUsize::MIN,
        [expired, next],
        MapFields::default(),
    );
    let (first, result) = batch.next().await.unwrap();
    assert_eq!(first, 0);
    assert!(result.is_err());
    let (second, result) = batch.next().await.unwrap();
    assert_eq!(second, 1);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("seed names a shard outside")
    );
    assert!(batch.next().await.is_none());
    Ok(())
}

#[tokio::test]
async fn cancelling_or_dropping_a_running_generation_reaps_its_process_and_removes_its_room()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut job, witness) = sleeping_game(&tmp)?;
    let destination = tmp.path().join("output");
    job.playable = Some(destination.clone());
    let frozen = prepare_source(&job, CancellationToken::new()).await?;
    for drop_future in [false, true] {
        fs::write(&witness, [])?;
        let cancel = CancellationToken::new();
        let args = (job.clone(), cancel.clone(), frozen.clone());
        let running = tokio::spawn(async move {
            generate_prepared(&args.0, MapFields::default(), args.1, args.2).await
        });
        let (pid, directory) = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let witness = fs::read_to_string(&witness).unwrap();
                if let Some((pid, path)) = witness.trim_end().split_once('\n') {
                    break (PathBuf::from("/proc").join(pid), PathBuf::from(path));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        assert!(pid.exists() && directory.is_dir());
        if drop_future {
            running.abort();
            assert!(running.await.unwrap_err().is_cancelled());
        } else {
            cancel.cancel();
            assert!(running.await?.is_err());
        }
        tokio::time::timeout(Duration::from_secs(15), async {
            while pid.exists() || directory.parent().unwrap().exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        assert!(!destination.exists());
    }
    Ok(())
}

/// Exercise both evidence boundaries and a native cold boot with two distinct shard seeds.
/// Run the test inside an offline worker with DST_WORLDGEN_TEST_INSTALL pointing to the game.
#[tokio::test]
#[ignore = "requires a dedicated server installation"]
async fn generate_and_reopen() -> Result<()> {
    let install = PathBuf::from(std::env::var("DST_WORLDGEN_TEST_INSTALL")?);
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let source = if let Ok(source) = std::env::var("DST_WORLDGEN_TEST_SOURCE") {
        PathBuf::from(source)
    } else {
        let source = root.join("source");
        fs::create_dir(&source)?;
        fs::write(
            source.join("cluster.ini"),
            "[SHARD]\nshard_enabled=true\nmaster_ip=127.0.0.1\ncluster_key=source-only\n[GAMEPLAY]\npause_when_empty=true\n",
        )?;
        for (shard, id, preset) in [
            ("surface", 1, "SURVIVAL_TOGETHER"),
            ("world-2", 7, "DST_CAVE"),
        ] {
            let dir = source.join(shard);
            fs::create_dir(&dir)?;
            fs::write(
                dir.join("server.ini"),
                format!(
                    "[SHARD]\nis_master={}\nid={id}\nname={shard}\n[NETWORK]\nserver_port={}\n[STEAM]\nmaster_server_port={}\n",
                    id == 1,
                    12000 + id,
                    27000 + id
                ),
            )?;
            fs::write(
                dir.join("worldgenoverride.lua"),
                format!(
                    "return {{override_enabled=true,worldgen_preset='{preset}',settings_preset='{preset}',overrides={{world_size='small'}}}}"
                ),
            )?;
        }
        source
    };
    let mut job = NativeJob::new(&source, &install);
    job.seeds = [("surface".into(), 12346), ("world-2".into(), 12347)].into();
    let playable = root.join("playable");
    let selected = root.join("selected");
    job.stage = NativeStage::AtGeneration;
    job.snapshots = Some(selected.clone());
    job.playable = Some(playable.clone());
    let frozen = prepare_source(&job, CancellationToken::new()).await?;
    let initial = generate_prepared(
        &job,
        MapFields::default(),
        CancellationToken::new(),
        frozen.clone(),
    )
    .await?;
    let files = RoomReader::open(&selected)?;
    for (name, shard) in &initial.shards {
        let expected = job.seeds[name];
        assert_eq!(
            shard.map.origin.seed.as_ref().map(|v| v.to_string()),
            Some(expected.to_string())
        );
        assert_eq!(shard.map.origin.stage, MapStage::AtGeneration);
        let exact = SnapshotRef {
            shard: name.clone(),
            session: shard.map.origin.session.clone().unwrap(),
            snapshot: shard.map.origin.snapshot_id.unwrap(),
        };
        assert_eq!(
            maps::read_snapshot(&files, &exact, &MapFields::default())?
                .map
                .tiles,
            shard.map.tiles
        );
        assert_eq!(
            shard.capture.playable_snapshot.as_ref().unwrap().session,
            exact.session
        );
        assert!(!playable.join(name).join("dst_server_driver.json").exists());
    }
    assert_eq!(initial.shards.len(), 2);
    assert!(fs::read(playable.join("cluster_token.txt"))?.is_empty());
    let native = &install
        .join("data/databundles/scripts.zip")
        .canonicalize()?;
    let bundle = crate::scripts::build_bundle(native, root.join("cold.zip"))?.path;
    let executable = prepare::install_view(
        &install,
        &root.join("cold-install"),
        &playable.join("mods"),
        &bundle,
    )?;
    let mut room = Room::open(
        &playable,
        executable,
        DriverOptions {
            extra_args: vec!["-offline".into(), "-skip_update_server_mods".into()],
            ..Default::default()
        },
        EventHub::default(),
        Default::default(),
    )?;
    Arc::get_mut(&mut room)
        .unwrap()
        .set_generation_installations(BTreeMap::new(), false);
    room.start_for(job.timeout, None).await?;
    for (name, state) in room.driver_states() {
        assert_eq!(
            state.session_id.as_deref(),
            initial.shards[&name].map.origin.session.as_deref()
        );
    }
    room.shutdown_priority().await?;
    drop(room);
    job.stage = NativeStage::AfterStartup;
    job.seeds.clear();
    job.playable = None;
    job.snapshots = None;
    let mut early_job = job.clone();
    early_job.stage = NativeStage::AtGeneration;
    let (startup, early) = tokio::try_join!(
        generate_prepared(
            &job,
            MapFields::default(),
            CancellationToken::new(),
            frozen.clone()
        ),
        generate_prepared(
            &early_job,
            MapFields::default(),
            CancellationToken::new(),
            frozen
        ),
    )?;
    let master = &startup.shards["surface"].map.origin;
    assert_eq!(
        startup.shards["world-2"].map.origin.snapshot_id,
        master.snapshot_id
    );
    assert_eq!(master.stage, MapStage::AfterStartup);
    assert_ne!(initial.shards["surface"].map.origin.session, master.session);
    assert_ne!(master.session, early.shards["surface"].map.origin.session);
    assert_eq!(
        early.shards["surface"].map.origin.stage,
        MapStage::AtGeneration
    );
    assert!(early.shards["surface"].capture.playable_snapshot.is_none());
    close_during_native_generation(&job).await?;
    Ok(())
}

/// Observe only children owned by this test process in its private Linux worker.
async fn close_during_native_generation(job: &NativeJob) -> Result<()> {
    use std::{collections::BTreeSet, net::UdpSocket, num::NonZeroUsize};
    let mut batch = crate::worldgen_batch::generate_many(
        NonZeroUsize::MIN,
        [job.clone()],
        MapFields::default(),
    );
    let parent = std::process::id().to_string();
    let observe = async {
        loop {
            let mut pids = Vec::new();
            let mut paths = None;
            for entry in fs::read_dir("/proc")? {
                let entry = entry?;
                let Ok(args) = fs::read(entry.path().join("cmdline")) else {
                    continue;
                };
                let args: Vec<_> = args.split(|&b| b == 0).collect();
                if !args
                    .windows(2)
                    .any(|a| a == [b"-monitor_parent_process".as_slice(), parent.as_bytes()])
                {
                    continue;
                }
                let Some(pair) = args
                    .windows(2)
                    .find(|a| a[0] == b"-persistent_storage_root")
                else {
                    continue;
                };
                let room = PathBuf::from(std::str::from_utf8(pair[1])?);
                let executable = Path::new(std::str::from_utf8(args[0])?);
                let scripts = executable
                    .parent()
                    .unwrap()
                    .join("../data/databundles/scripts.zip");
                paths = Some((room, fs::read_link(scripts)?));
                pids.push(entry.path());
            }
            if pids.len() == 2
                && let Some((room, scripts)) = paths
                && let Ok(log) = fs::read_to_string(room.join("surface/server_log.txt"))
                && log.contains("[Story Gen]")
            {
                let cluster = crate::configuration::discover(&room)?;
                let mut ports = BTreeSet::from([cluster.master_port]);
                for shard in cluster.shards {
                    ports.extend([shard.server_port, shard.master_server_port]);
                }
                let bound = fs::read_to_string("/proc/net/udp")?
                    .lines()
                    .filter_map(|line| {
                        let (_, port) = line.split_whitespace().nth(1)?.split_once(':')?;
                        u16::from_str_radix(port, 16).ok()
                    })
                    .collect::<BTreeSet<_>>();
                if ports.iter().any(|p| bound.contains(p)) {
                    break Ok::<_, anyhow::Error>((pids, room, scripts, ports));
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let observation = tokio::select! {
        done=batch.next()=>return Err(anyhow!("native job ended before cancellation check: {:?}",done.map(|(_,r)| r.err()))),
        observed=tokio::time::timeout(Duration::from_secs(180),observe)=>observed??,
    };
    let (pids, room, scripts, ports) = observation;
    batch.close().await;
    for pid in &pids {
        assert!(
            !pid.exists(),
            "native child still present: {}",
            pid.display()
        );
    }
    let reopened = ports
        .iter()
        .map(|&p| UdpSocket::bind(("0.0.0.0", p)))
        .collect::<std::io::Result<Vec<_>>>()?;
    assert!(!room.parent().unwrap().exists());
    assert!(!scripts.parent().unwrap().exists());
    eprintln!(
        "cancelled {} generating shards; rebound {} configured UDP ports; private room and frozen inputs removed",
        pids.len(),
        reopened.len()
    );
    Ok(())
}

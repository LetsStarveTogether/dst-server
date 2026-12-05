use super::*;
use crate::{files::RoomReader, maps};
use std::{fs, num::NonZeroUsize};

pub(super) fn sleeping_game(tmp: &tempfile::TempDir) -> Result<(NativeJob, PathBuf)> {
    use std::io::Write;
    let install = tmp.path().join("install");
    let binary = install.join(crate::mods::EXECUTABLE);
    fs::create_dir_all(binary.parent().unwrap())?;
    crate::test_support::write_executable(
        &binary,
        b"#!/bin/sh\nprintf '%s\\n%s\\n' \"$$\" \"$2\" > witness\nexec sleep 120\n",
    );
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
fn native_source_only_reads_bounded_regular_version_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, _) = sleeping_game(&tmp)?;
    let version = job.install.join("version.txt");
    let target = job.install.join("version-source");
    fs::rename(&version, &target)?;
    std::os::unix::fs::symlink(&target, &version)?;
    assert_eq!(prepare::freeze(&job)?.build, "1");
    fs::write(&target, [b'1'; 129])?;
    assert!(prepare::freeze(&job).is_err());
    fs::remove_file(&target)?;
    let fifo = std::ffi::CString::new(target.as_os_str().as_encoded_bytes())?;
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(prepare::freeze(&job).err());
    });
    let error = receive
        .recv_timeout(Duration::from_secs(5))?
        .expect("accepted a version FIFO");
    assert!(format!("{error:#}").contains("regular file"));
    Ok(())
}

fn updating_game(tmp: &tempfile::TempDir) -> Result<(NativeJob, PathBuf)> {
    let (job, witness) = sleeping_game(tmp)?;
    crate::test_support::write_executable(
        &job.install.join(crate::mods::EXECUTABLE),
        format!(
            "#!/bin/sh -e\ncat ../{} > witness\nmkdir -p ../mods/workshop-42\n: > ../mods/workshop-42/modinfo.lua\necho '{}'\n",
            crate::mods::SETUP,
            crate::mods::UPDATE_COMPLETE,
        ),
    );
    Ok((job, witness))
}

async fn prepare_source(job: &NativeJob) -> Result<Arc<FrozenSource>> {
    SharedSource::default()
        .prepare(job, &CancellationToken::new(), Instant::now() + job.timeout)
        .await
}

#[tokio::test]
async fn native_source_only_skips_downloads_for_fully_cached_literal_setups() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, witness) = updating_game(&tmp)?;
    let cached = job.source.join("mods/workshop-42");
    fs::create_dir_all(&cached)?;
    fs::write(cached.join("modinfo.lua"), [])?;
    let setup = job.source.join(crate::mods::SETUP);
    fs::write(&setup, "ServerModSetup('42')")?;
    prepare_source(&job).await?;
    assert!(fs::read(&witness)?.is_empty());
    let dynamic = "ServerModSetup('42')\nlocal id = '99'; ServerModSetup(id)";
    fs::write(setup, dynamic)?;
    prepare_source(&job).await?;
    assert_eq!(fs::read_to_string(witness)?, dynamic);
    Ok(())
}

#[tokio::test]
async fn native_source_fills_only_missing_mods_from_the_installation_ugc_cache() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, witness) = updating_game(&tmp)?;
    let cache = Path::new("mods/ugc/content/322330");
    for id in ["42", "43", "44", "45"] {
        let path = job.install.join(cache).join(id);
        fs::create_dir_all(&path)?;
        fs::write(path.join("modinfo.lua"), id)?;
        fs::write(path.join("modmain.lua"), id)?;
    }
    fs::create_dir_all(job.source.join("mods/workshop-44"))?;
    fs::write(job.source.join("mods/workshop-44/modinfo.lua"), "room")?;
    fs::write(
        job.source.join(crate::mods::SETUP),
        "return ((ServerModSetup('43')))",
    )?;
    fs::write(
        job.source.join("mods/modsettings.lua"),
        "ForceEnableMod('42'); local function ForceEnableMod() end; ForceEnableMod('45')",
    )?;
    fs::write(
        job.source.join("Master/modoverrides.lua"),
        "return {['workshop-44']={enabled=true}}",
    )?;
    let frozen = prepare_source(&job).await?;
    assert!(fs::read(witness)?.is_empty());
    let staged = frozen.template.join(cache);
    assert_eq!(fs::read_to_string(staged.join("42/modmain.lua"))?, "42");
    assert_eq!(fs::read_to_string(staged.join("43/modmain.lua"))?, "43");
    assert!(!staged.join("44").exists());
    assert!(!staged.join("45").exists());
    Ok(())
}

#[tokio::test]
async fn native_source_stages_forced_local_and_workshop_mods() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, witness) = updating_game(&tmp)?;
    let local = job.install.join("mods/localmap");
    fs::create_dir_all(&local)?;
    fs::write(local.join("modinfo.lua"), "name='localmap'")?;
    fs::create_dir(job.source.join("mods"))?;
    fs::write(
        job.source.join("mods/modsettings.lua"),
        "ForceEnableMod('localmap')\nlocal id = '42'\nForceEnableMod(id)\ndo local ForceEnableMod end\nreturn ((ForceEnableMod('42')))",
    )?;
    let frozen = prepare_source(&job).await?;
    assert!(frozen.template.join("mods/localmap/modinfo.lua").is_file());
    assert_eq!(
        crate::mods::scan_setup(&fs::read_to_string(witness)?)?.items,
        [42].into()
    );
    assert!(fs::read(frozen.template.join(crate::mods::SETUP))?.is_empty());
    Ok(())
}

#[test]
fn native_source_rejects_forced_mod_paths_outside_the_mod_directory() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, _) = sleeping_game(&tmp)?;
    fs::create_dir(job.source.join("mods"))?;
    fs::write(
        job.source.join("mods/modsettings.lua"),
        "ForceEnableMod('../escape')",
    )?;
    assert!(prepare::freeze(&job).is_err());
    let outside = tmp.path().join("outside");
    fs::create_dir_all(outside.join("322330/42"))?;
    fs::write(outside.join("322330/42/modinfo.lua"), [])?;
    fs::create_dir_all(job.install.join("mods/ugc"))?;
    std::os::unix::fs::symlink(&outside, job.install.join("mods/ugc/content"))?;
    fs::write(
        job.source.join("mods/modsettings.lua"),
        "ForceEnableMod('42')",
    )?;
    assert!(prepare::freeze(&job).is_err());
    Ok(())
}

#[test]
fn native_world_presets_follow_dynamic_installation_mods() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, _) = sleeping_game(&tmp)?;
    fs::create_dir(job.install.join("mods"))?;
    let settings = job.install.join("mods/modsettings.lua");
    fs::write(&settings, "local x = 'localmap'; ForceEnableMod(x)")?;
    let dir = Path::new("Master/save/world_presets");
    let presets = job.source.join(dir);
    fs::create_dir_all(presets.join("nested"))?;
    for name in [
        "CUSTOM_A.wgp",
        "CUSTOM_B.wsp",
        "nested/CUSTOM_C.wsp",
        "private.wgp",
        "CUSTOM_D.txt",
    ] {
        fs::write(presets.join(name), name)?;
    }
    let frozen = prepare::freeze(&job)?;
    let copied = frozen.template.join(dir);
    assert!(copied.join("CUSTOM_A.wgp").is_file());
    assert!(copied.join("CUSTOM_B.wsp").is_file());
    assert_eq!(copied.read_dir()?.count(), 2);
    std::os::unix::fs::symlink(
        job.install.join("version.txt"),
        presets.join("CUSTOM_LINK.wgp"),
    )?;
    assert!(prepare::freeze(&job).is_err());
    fs::write(settings, "EnableModDebugPrint()")?;
    assert!(!prepare::freeze(&job)?.template.join(dir).exists());
    Ok(())
}

#[test]
fn native_world_presets_follow_mod_overrides_per_shard() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, _) = sleeping_game(&tmp)?;
    fs::write(
        job.source.join("cluster.ini"),
        "[SHARD]\nshard_enabled=true\nmaster_ip=127.0.0.1\n",
    )?;
    let preset = Path::new("save/world_presets/CUSTOM_A.wgp");
    for shard in ["Master", "Caves"] {
        let path = job.source.join(shard).join(preset);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, shard)?;
    }
    fs::write(
        job.source.join("Caves/server.ini"),
        "[SHARD]\nis_master=false\nname=Caves\nid=2\n[NETWORK]\nserver_port=12002\n[STEAM]\nmaster_server_port=27018\n",
    )?;
    for (script, modded) in [
        ("local on = true; return {localmap={enabled=on}}", true),
        ("return {localmap={enabled=true}}", true),
        ("return {localmap={enabled=false}}", false),
    ] {
        fs::write(job.source.join("Master/modoverrides.lua"), script)?;
        let frozen = prepare::freeze(&job)?;
        assert_eq!(
            frozen.template.join("Master").join(preset).is_file(),
            modded
        );
        assert!(!frozen.template.join("Caves").join(preset).exists());
    }
    Ok(())
}

#[test]
fn native_world_presets_follow_active_references_without_following_save_links() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, _) = sleeping_game(&tmp)?;
    fs::write(
        job.source.join("cluster.ini"),
        "[MISC]\nmods_enabled=false\n",
    )?;
    let shard = job.source.join("Master");
    let world = shard.join("worldgenoverride.lua");
    fs::write(
        &world,
        "return {override_enabled=true,worldgen_preset='CUSTOM_FROST'}",
    )?;
    assert!(prepare::freeze(&job).is_err());
    let save = tmp.path().join("private");
    let presets = save.join("world_presets");
    fs::create_dir_all(&presets)?;
    let used = "CUSTOM_FROST.wgp";
    let unused = "CUSTOM_FROST.wsp";
    fs::write(
        presets.join(used),
        "return {baseid='SURVIVAL_TOGETHER',name='Frost',desc='',overrides={}}",
    )?;
    fs::write(presets.join(unused), "private")?;
    std::os::unix::fs::symlink(&save, shard.join("save"))?;
    assert!(prepare::freeze(&job).is_err());
    fs::remove_file(shard.join("save"))?;
    fs::rename(save, shard.join("save"))?;
    for dynamic in [false, true] {
        if dynamic {
            fs::write(
                &world,
                "local p = 'CUSTOM_FROST' return {override_enabled=true,preset=p}",
            )?;
        }
        let frozen = prepare::freeze(&job)?;
        let (_work, prepared) = prepare::prepare(&frozen, &job)?;
        let output = tmp.path().join(format!("published-{dynamic}"));
        prepare::stage_room(&prepared, &frozen, &output, || Ok(()))?.publish()?;
        let dir = output.join("Master/save/world_presets");
        assert!(dir.join(used).is_file());
        assert_eq!(dir.join(unused).exists(), dynamic);
    }
    Ok(())
}

#[test]
fn playable_room_requires_a_complete_latest_snapshot_in_the_sampled_session() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut job, _) = sleeping_game(&tmp)?;
    let selected = tmp.path().join("selected");
    let playable = tmp.path().join("playable");
    job.snapshots = Some(selected.clone());
    job.playable = Some(playable.clone());
    let frozen = prepare::freeze(&job)?;
    let (_private, prepared) = prepare::prepare(&frozen, &job)?;
    let room = RoomReader::open(&prepared.cluster.directory)?;
    let save = room.directory().join("Master/save");
    let session = save.join("session/current");
    let index = save.join("shardindex");
    let world = r#"return {map={width=1,height=1,tiles="VlJTTgABAAAAAQA="}}"#;
    fs::create_dir_all(&session)?;
    fs::write(&index, "return {server={},session_id='current'}")?;
    fs::write(session.join("0000000001"), world)?;
    let map = maps::read_room(&room, "Master", None, &MapFields::default())?;
    let preview = SnapshotRef::try_from(&map.origin)?;
    maps::pin_world(&room, &preview, prepared.selected.as_ref().unwrap())?;
    let shard = NativeShard {
        map,
        capture: NativeCapture {
            attempts: None,
            playable_snapshot: None,
        },
    };
    let publish_room = || {
        let result = NativeGeneration {
            shards: [("Master".into(), shard.clone())].into(),
        };
        publish(&job, &prepared, &frozen, result, || Ok(()))
    };
    let latest = session.join("0000000002");
    let valid = |meta: &str| {
        crate::test_support::SAVED_FOREST.replace(
            r#"session_identifier="0123456789ABCDEF",saveversion=5.27"#,
            meta,
        )
    };
    for damaged in [
        "local savedata = {}",
        "return {map={}}",
        world,
        &valid("saveversion=5.27"),
        &valid("session_identifier='current'"),
        &valid("session_identifier='other', saveversion=5.27"),
        &valid("session_identifier='current', saveversion='no'"),
    ] {
        fs::write(&latest, damaged)?;
        let error = publish_room().unwrap_err();
        assert!(format!("{error:#}").contains("0000000002"));
        assert!(!selected.exists() && !playable.exists());
    }
    fs::write(
        &latest,
        valid("session_identifier='current', saveversion=5.27"),
    )?;
    fs::rename(&session, save.join("session/other"))?;
    fs::write(&index, "return {server={},session_id='other'}")?;
    assert!(publish_room().unwrap_err().to_string().contains("session"));
    assert!(!selected.exists() && !playable.exists());

    fs::rename(save.join("session/other"), &session)?;
    fs::write(index, "return {server={},session_id='current'}")?;
    let result = publish_room()?;
    let shard = &result.shards["Master"];
    assert_eq!(SnapshotRef::try_from(&shard.map.origin)?, preview);
    assert!(selected.join(preview.world_file()?).is_file());
    let stopped = shard.capture.playable_snapshot.as_ref().unwrap();
    assert_eq!(stopped.snapshot, 2);
    assert!(playable.join(stopped.world_file()?).is_file());
    Ok(())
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
            let output = tmp.path().join(format!("{stage:?}"));
            prepare::stage_room(&prepared, &frozen, &output, || Ok(()))?.publish()?;
            assert_eq!(pause(&output)?.as_deref(), original);
        }
        assert_eq!(fs::read_to_string(config)?, contents);
    }
    Ok(())
}

#[tokio::test]
async fn a_timed_out_input_allows_the_next_seed_to_prepare_again() -> Result<()> {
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
async fn waiting_for_shared_mods_uses_the_waiters_own_timeout() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (first, witness) = sleeping_game(&tmp)?;
    fs::create_dir(first.source.join("mods"))?;
    fs::write(
        first.source.join(crate::mods::SETUP),
        "ServerModSetup('42')",
    )?;
    let mut short = first.clone();
    short.timeout = Duration::from_millis(50);
    // Let the updater start before admitting the short job into the second slot.
    let mut batch = crate::worldgen_batch::try_generate_many(
        NonZeroUsize::new(2).unwrap(),
        [Ok(first), Err(anyhow!("bad input")), Ok(short)],
        MapFields::default(),
    );
    assert_eq!(batch.next().await.unwrap().0, 1);
    let updater = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let pid = fs::read_to_string(&witness).unwrap();
            if !pid.is_empty() {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    let waited = tokio::time::timeout(Duration::from_secs(2), batch.next()).await;
    batch.close().await.unwrap();
    let (index, result) = waited?.unwrap();
    assert_eq!(index, 2);
    assert_eq!(
        result.unwrap_err().downcast::<Error>()?.code,
        ErrorCode::Timeout
    );
    assert_eq!(fs::read_to_string(witness)?, updater);
    Ok(())
}

#[tokio::test]
async fn cancelling_or_dropping_a_running_generation_reaps_its_process_and_removes_its_room()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut job, witness) = sleeping_game(&tmp)?;
    let destination = tmp.path().join("output");
    job.playable = Some(destination.clone());
    for drop_future in [false, true] {
        fs::write(&witness, [])?;
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let job = job.clone();
        let running = tokio::spawn(async move {
            if drop_future {
                generate(&job, MapFields::default()).await
            } else {
                run(job, MapFields::default(), task_cancel, Arc::default()).await
            }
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
            let error = running.await?.unwrap_err().downcast::<Error>()?;
            assert!(error.message.contains("native generation cancelled"));
            assert!(!error.cleanup_failed());
            assert!(!pid.exists() && !directory.parent().unwrap().exists());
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

#[tokio::test]
async fn native_rejection_keeps_attempts_without_a_cleanup_failure() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, _) = sleeping_game(&tmp)?;
    crate::test_support::write_executable(
        &job.install.join(crate::mods::EXECUTABLE),
        b"#!/bin/sh\necho '[00:00:05]: Generating world with these parameters:' > \"$2/Master/server_log.txt\"\nexit 1\n",
    );
    let error = generate(&job, MapFields::default())
        .await
        .unwrap_err()
        .downcast::<Error>()?;
    assert!(!error.cleanup_failed());
    assert_eq!(
        error.details()["attempts_by_shard"]["Master"]["generate_new_calls"],
        1
    );
    Ok(())
}

#[test]
fn failed_reap_preserves_timeout_and_shard_evidence() -> Result<()> {
    let stop = StopResult {
        force_requested: true,
        shards: vec![model::ShardResult {
            shard: "Master".into(),
            result: Outcome::Success {
                value: model::ShardStopped {
                    returncode: None,
                    forced: true,
                    output_drained: false,
                    protocol_error: None,
                    stats: Default::default(),
                },
            },
        }],
    };
    let timeout = timed_out().with_details(serde_json::json!({"stage": "startup"}));
    let error = finish_room::<()>(Err(timeout.into()), Ok(stop)).unwrap_err();
    let error = attempts::failure(error, &[("Master".into(), None)].into()).downcast::<Error>()?;
    assert!(error.cleanup_failed());
    assert_eq!(error.code, ErrorCode::Timeout);
    assert!(error.message.contains("native generation timed out"));
    assert_eq!(error.details()["stage"], "startup");
    assert_eq!(
        error.details()["reap"]["details"]["shards"][0]["shard"],
        "Master"
    );
    assert_eq!(
        error.details()["attempts_by_shard"],
        serde_json::json!({"Master": null})
    );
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
    let custom = std::env::var_os("DST_WORLDGEN_TEST_SOURCE");
    let source = if let Some(source) = &custom {
        PathBuf::from(source)
    } else {
        let source = root.join("source");
        fs::create_dir(&source)?;
        fs::write(
            source.join("cluster.ini"),
            "[SHARD]\nshard_enabled=true\nmaster_ip=127.0.0.1\ncluster_key=source-only\n[GAMEPLAY]\npause_when_empty=true\n",
        )?;
        for (shard, name, id, preset) in [
            ("surface", "Fields", 1, "SURVIVAL_TOGETHER"),
            ("world-2", "Caves", 7, "DST_CAVE"),
        ] {
            let dir = source.join(shard);
            fs::create_dir(&dir)?;
            fs::write(
                dir.join("server.ini"),
                format!(
                    "[SHARD]\nis_master={}\nid={id}\nname={name}\n[NETWORK]\nserver_port={}\n[STEAM]\nmaster_server_port={}\n",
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
    let initial = generate(&job, MapFields::default()).await?;
    let files = RoomReader::open(&selected)?;
    for (name, shard) in &initial.shards {
        let expected = job.seeds[name];
        assert_eq!(
            shard.map.origin.seed.as_ref().map(|v| v.to_string()),
            Some(expected.to_string())
        );
        assert_eq!(shard.map.origin.stage, MapStage::AtGeneration);
        let exact = SnapshotRef::try_from(&shard.map.origin)?;
        assert_eq!(&exact.shard, name);
        assert_eq!(
            maps::read_snapshot(&files, &exact, &MapFields::default())?.tiles,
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
    cold_boot(&install, &playable, &bundle, job.timeout, |name| {
        initial.shards[name].map.origin.session.as_deref().unwrap()
    })
    .await?;
    if custom.is_none() {
        let rust = root.join("rust");
        let generated = generate_vanilla(
            &read_vanilla_room(&source)?,
            &job.seeds,
            &MapFields::default(),
            GenerationOutput {
                playable: Some(&rust),
                ..Default::default()
            },
        )?;
        cold_boot(&install, &rust, &bundle, job.timeout, |name| {
            generated[name].map.origin.session.as_deref().unwrap()
        })
        .await?;
    }
    job.stage = NativeStage::AfterStartup;
    job.seeds.clear();
    job.playable = None;
    job.snapshots = None;
    let mut early_job = job.clone();
    early_job.stage = NativeStage::AtGeneration;
    let mut batch = crate::worldgen_batch::generate_many(
        NonZeroUsize::new(2).unwrap(),
        [job.clone(), early_job],
        MapFields::default(),
    );
    let mut results = BTreeMap::new();
    while let Some((i, result)) = batch.next().await {
        results.insert(i, result?);
    }
    let (startup, early) = (&results[&0], &results[&1]);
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

async fn cold_boot<'a>(
    install: &Path,
    playable: &Path,
    bundle: &Path,
    timeout: Duration,
    expected: impl Fn(&str) -> &'a str,
) -> Result<()> {
    let cold = tempfile::tempdir()?;
    let executable = prepare::install_view(install, cold.path(), &playable.join("mods"), bundle)?;
    let mut room = Room::open(
        playable,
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
    room.start_for(timeout, None).await?;
    let states = room.driver_states();
    room.shutdown_priority().await?;
    assert_eq!(states.len(), 2);
    for (name, state) in states {
        assert_eq!(state.session_id.as_deref(), Some(expected(&name)));
    }
    Ok(())
}

/// Observe only children owned by this test process in its private Linux worker.
async fn close_during_native_generation(job: &NativeJob) -> Result<()> {
    use std::{collections::BTreeSet, net::UdpSocket};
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
    batch.close().await.unwrap();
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

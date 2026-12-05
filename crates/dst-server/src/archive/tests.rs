use super::importing::import_cluster;
use super::*;
use crate::settings::ClusterConfig;
use crate::{files::RoomLock, lua};
use ::zip::{ZipWriter, write::SimpleFileOptions};
use std::io::{Read, Write};
use std::time::Duration;
use tempfile::TempDir;

async fn import_directory(path: &Path) -> ImportedCluster {
    import_cluster(ImportSource::Path(path.into()))
        .await
        .unwrap()
}

async fn import_to(source: ImportSource, destination: PathBuf) -> Result<ClusterConfig> {
    let imported = import_cluster(source).await?;
    imported.save(destination)?;
    Ok(imported.configuration().clone())
}

async fn compress_room(root: &Path, number: u16, options: &ExportOptions) -> ClusterArchive {
    let reader = RoomReader::open(root).unwrap();
    prepare(&reader, number, options)
        .unwrap()
        .compress()
        .await
        .unwrap()
}

#[test]
fn successive_exports_have_unique_names() {
    let source = cluster();
    let reader = RoomReader::open(source.path()).unwrap();
    let mut names = std::collections::BTreeSet::new();
    for _ in 0..32 {
        let archive = prepare(&reader, 1, &options()).unwrap();
        assert!(
            names.insert(archive.filename),
            "an export reused an archive name"
        );
    }
}

#[tokio::test]
async fn forge_export_preserves_empty_mod_settings_and_its_level() {
    let source = tempfile::tempdir().unwrap();
    let cluster = crate::rooms::Catalog::lst()
        .validated_template("forge", 1, None, None, None)
        .unwrap();
    let mut room = RoomLock::try_acquire(source.path()).unwrap();
    cluster
        .save(
            &mut room.while_stopped(),
            crate::files::PermissionFiles::Preserve,
        )
        .unwrap();
    let archive = prepare(&room, 1, &options())
        .unwrap()
        .compress()
        .await
        .unwrap();
    assert!(contents(archive.try_clone().unwrap())["001/mods/modsettings.lua"].is_empty());
    let restored = import_cluster(ImportSource::Archive(archive.into_file()))
        .await
        .unwrap();
    let level = Path::new("xforge/leveldataoverride.lua");
    assert_eq!(
        restored.files()[level],
        fs::read(source.path().join(level)).unwrap()
    );
}

fn zip_archive(entries: &[(String, Vec<u8>)]) -> File {
    let mut writer = ZipWriter::new(memory_file().unwrap());
    for (name, bytes) in entries {
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap()
}

fn finish_solid_archive(
    mut writer: ArchiveWriter<File>,
    entries: &[(String, Vec<u8>)],
) -> Result<File> {
    writer.push_archive_entries(
        entries
            .iter()
            .map(|(name, _)| ArchiveEntry::new_file(name))
            .collect(),
        entries
            .iter()
            .map(|(_, bytes)| sevenz_turbo::SourceReader::new(Cursor::new(bytes)))
            .collect(),
    )?;
    Ok(writer.finish()?)
}

fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn visit(root: &Path, directory: &Path, entries: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, entries);
            } else {
                entries.push((
                    path.strip_prefix(root).unwrap().to_str().unwrap().into(),
                    fs::read(path).unwrap(),
                ));
            }
        }
    }
    let mut entries = Vec::new();
    visit(root, root, &mut entries);
    entries.sort();
    entries
}

#[track_caller]
fn assert_apply_rejected(
    imported: &ImportedCluster,
    target: &Path,
    level: ImportLevel,
    expected: &str,
) {
    let before = tree(target);
    let error = imported.apply(target, level).unwrap_err();
    assert!(format!("{error:#}").contains(expected), "{error:#}");
    assert_eq!(tree(target), before);
}

const PRESET: &[u8] = br#"KLEI     1 return {baseid="SURVIVAL_TOGETHER",name="Frost",desc="",version=1,overrides={day="onlyday"}}"#;

fn custom_settings(root: &Path) {
    fs::write(
        root.join("forest/worldgenoverride.lua"),
        "return {override_enabled=true,settings_preset='CUSTOM_冬 日',worldgen_preset='SURVIVAL_TOGETHER'}",
    )
    .unwrap();
    let presets = root.join("forest/save/world_presets");
    fs::write(presets.join("CUSTOM_冬 日.wsp"), PRESET).unwrap();
    fs::write(presets.join("CUSTOM_冬 日.wgp"), b"private").unwrap();
}

#[tokio::test]
async fn custom_presets_follow_the_export_configuration_and_fail_closed() -> Result<()> {
    let source = cluster();
    let room = RoomReader::open(source.path())?;
    let original = ClusterConfig::load(&room)?;
    let shard = source.path().join("forest");
    let world = shard.join("worldgenoverride.lua");
    let directory = shard.join("save/world_presets");
    let path = directory.join("CUSTOM_FROST.wgp");
    fs::write(
        &world,
        "return {override_enabled=true,preset='CUSTOM_FROST'}",
    )?;
    fs::write(directory.join("CUSTOM_FROST.wsp"), PRESET)?;
    let mut export = options();
    export.configuration = Some(original.into());
    let archive = prepare(&room, 1, &export)?;
    assert!(
        !archive
            .entries
            .keys()
            .any(|p| p.starts_with("forest/save/world_presets"))
    );
    let custom = ClusterConfig::load(&room)?;
    for bytes in [
        None,
        Some(&b"return {overrides={}}"[..]),
        Some(&b"return os.exit()"[..]),
    ] {
        if let Some(bytes) = bytes {
            fs::write(&path, bytes)?;
        }
        assert!(prepare(&room, 1, &options()).is_err());
        assert!(
            import_cluster(ImportSource::Archive(zip_archive(&tree(source.path()))))
                .await
                .is_err()
        );
    }
    fs::write(&path, PRESET)?;
    fs::write(
        &world,
        "return {override_enabled=false,preset='CUSTOM_FROST'}",
    )?;
    let archive = prepare(&room, 1, &options())?;
    assert!(
        !archive
            .entries
            .keys()
            .any(|p| p.starts_with("forest/save/world_presets"))
    );
    export.configuration = Some(custom.into());
    let archive = prepare(&room, 1, &export)?;
    for ext in ["wgp", "wsp"] {
        let member = PathBuf::from(format!("forest/save/world_presets/CUSTOM_FROST.{ext}"));
        assert_eq!(archive.entries[&member], PRESET);
    }
    fs::write(
        &world,
        "return {override_enabled=true,preset='CUSTOM_X/../Y'}",
    )?;
    assert!(prepare(&room, 1, &options()).is_err());
    Ok(())
}

#[tokio::test]
async fn applying_custom_presets_preserves_local_files_on_conflicts() -> Result<()> {
    let source = cluster();
    custom_settings(source.path());
    let imported = import_directory(source.path()).await;
    let target = cluster();
    drop(RoomLock::try_acquire(target.path())?);
    let directory = target.path().join("forest/save/world_presets");
    let other = directory.join("custom_冬 日.wsp");
    fs::write(&other, "local")?;
    assert_apply_rejected(&imported, target.path(), ImportLevel::All, "collide");
    let path = directory.join("CUSTOM_冬 日.wsp");
    fs::rename(other, &path)?;
    assert_apply_rejected(
        &imported,
        target.path(),
        ImportLevel::Runtime,
        "already exists",
    );
    imported.apply(target.path(), ImportLevel::Data)?;
    assert_eq!(fs::read(&path)?, b"local");
    fs::write(&path, PRESET)?;
    imported.apply(target.path(), ImportLevel::Runtime)?;
    assert_eq!(fs::read(&path)?, PRESET);
    fs::remove_file(path)?;
    std::os::unix::fs::symlink(source.path(), directory.join("link"))?;
    assert_apply_rejected(&imported, target.path(), ImportLevel::All, "symlink");
    Ok(())
}

#[tokio::test]
async fn apply_import_replaces_cumulative_layers_and_preserves_other_files() {
    use std::os::unix::fs::MetadataExt;
    let source = cluster();
    write_activity(source.path(), b"private-source-statistics");
    add_secondary(source.path());
    fs::remove_file(source.path().join("underground/worldgenoverride.lua")).unwrap();
    custom_settings(source.path());
    let imported = import_directory(source.path()).await;
    for level in [ImportLevel::Data, ImportLevel::Runtime, ImportLevel::All] {
        let target = cluster();
        write_activity(target.path(), b"local-statistics");
        add_secondary(target.path());
        fs::rename(target.path().join("forest"), target.path().join("Surface")).unwrap();
        fs::rename(
            target.path().join("underground"),
            target.path().join("Below"),
        )
        .unwrap();
        let cluster_ini = fs::read_to_string(target.path().join("cluster.ini"))
            .unwrap()
            .replace("Shared", "Existing")
            .replace("private-password", "local-password")
            .replace(
                "steam_group_id = 123",
                "steam_group_id = 456\nsteam_group_admins = true",
            );
        fs::write(target.path().join("cluster.ini"), cluster_ini).unwrap();
        fs::write(target.path().join("whitelist.txt"), b"KU_abcdef12\n").unwrap();
        fs::write(target.path().join("blocklist.txt"), b"KU_abcdef13\n").unwrap();
        fs::write(
            target.path().join("Surface/modoverrides.lua"),
            b"return {local_mod={enabled=true}}",
        )
        .unwrap();
        fs::write(
            target.path().join("Surface/leveldataoverride.lua"),
            b"return {id=\"SAVED\",name=\"world\",desc=\"\",location=\"forest\",overrides={task_set=\"default\",day=\"onlynight\"}}",
        )
        .unwrap();
        fs::write(
            target
                .path()
                .join("Surface/save/session/0123456789ABCDEF/old-world"),
            b"old world",
        )
        .unwrap();
        fs::write(target.path().join(".dst-server.json"), br#"{"policy":{"idle_regeneration":true},"template":"custom","recovery":{"phase":"used","shards":["Surface"]}}"#).unwrap();
        let mut room = RoomLock::try_acquire(target.path()).unwrap();
        let mut policy_state = crate::policy::PolicyState::default();
        policy_state.queue_mod_update(false).unwrap();
        policy_state.save(&mut room).unwrap();
        drop(room);
        let before: BTreeMap<_, _> = tree(target.path()).into_iter().collect();
        let lock_inode = fs::metadata(target.path().join(crate::files::ROOM_LOCK_FILE))
            .unwrap()
            .ino();
        let cache = target
            .path()
            .join("mods/ugc/content/322330/mod/modmain.lua");
        let cache_inode = fs::metadata(&cache).unwrap().ino();

        let configuration = imported.apply(target.path(), level).unwrap();
        let settings = configuration.data().settings();
        assert_eq!(
            settings.cluster_password().as_deref(),
            Some("local-password")
        );
        assert_eq!(settings.steam_group_id(), 456);
        assert!(settings.steam_group_only() && settings.steam_group_admins());
        let presets = target.path().join("Surface/save/world_presets");
        assert_eq!(
            fs::read(presets.join("preset")).unwrap(),
            b"private-preset-cache"
        );
        assert_eq!(
            presets.join("CUSTOM_冬 日.wsp").exists(),
            level >= ImportLevel::Runtime
        );
        assert!(!presets.join("CUSTOM_冬 日.wgp").exists());
        assert_eq!(
            configuration.resolved(),
            ClusterConfig::load(&RoomReader::open(target.path()).unwrap())
                .unwrap()
                .resolved()
        );
        for (path, bytes) in before {
            let parts: Vec<_> = path.split('/').collect();
            let save = parts.get(1) == Some(&"save");
            let runtime = path.starts_with("mods/")
                && matches!(
                    parts.last(),
                    Some(&"modsettings.lua" | &"dedicated_server_mods_setup.lua")
                )
                || matches!(
                    parts.get(1),
                    Some(&"modoverrides.lua" | &"worldgenoverride.lua" | &"leveldataoverride.lua")
                );
            let ini = path == "cluster.ini" || parts.get(1) == Some(&"server.ini");
            if !save
                && !(runtime && level >= ImportLevel::Runtime)
                && !(ini && level == ImportLevel::All)
                && path != crate::files::STATE_FILE
            {
                assert_eq!(
                    fs::read(target.path().join(&path)).unwrap(),
                    bytes,
                    "{level:?}: {path}"
                );
            }
        }
        assert_eq!(
            fs::metadata(target.path().join(crate::files::ROOM_LOCK_FILE))
                .unwrap()
                .ino(),
            lock_inode
        );
        assert_eq!(fs::metadata(&cache).unwrap().ino(), cache_inode);
        assert_eq!(
            fs::read(
                target
                    .path()
                    .join("Surface/save/session/0123456789ABCDEF/0000000001")
            )
            .unwrap(),
            FOREST
        );
        assert!(
            !target
                .path()
                .join("Surface/save/session/0123456789ABCDEF/old-world")
                .exists()
        );
        assert!(!target.path().join("Surface/save/server_temp").exists());
        let player = if level == ImportLevel::All {
            "KU_ABCDEFG__"
        } else {
            "A7H8MC6JHT1V"
        };
        assert_eq!(
            fs::read(target.path().join(format!(
                "Below/save/session/FEDCBA9876543210/{player}/0000000002"
            )))
            .unwrap(),
            b"cave-player\0\xff"
        );
        let index = lua::parse_return_table(
            &fs::read_to_string(target.path().join("Below/save/shardindex")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            index["server"]["encode_user_path"],
            level != ImportLevel::All
        );
        if level >= ImportLevel::Runtime {
            assert_eq!(
                fs::read(target.path().join("Surface/modoverrides.lua")).unwrap(),
                imported.files()[Path::new("forest/modoverrides.lua")]
            );
            assert!(!target.path().join("Surface/leveldataoverride.lua").exists());
            assert!(!target.path().join("Below/worldgenoverride.lua").exists());
            // A restored configuration describes the files on disk, with removed overrides absent.
            let shards = &configuration.to_value()["shards"];
            assert!(shards["Surface"].get("level").is_none());
            assert!(shards["Below"].get("world").is_none());
        }
        assert_eq!(
            configuration.resolved()["settings"]["cluster_name"],
            if level == ImportLevel::All {
                "Shared"
            } else {
                "Existing"
            }
        );
        let state: serde_json::Value = serde_json::from_slice(
            &fs::read(target.path().join(crate::files::STATE_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            state,
            serde_json::json!({"policy":{"idle_regeneration":true},"template":"custom"})
        );
        let mut room = RoomLock::try_acquire(target.path()).unwrap();
        assert!(
            crate::policy::Policy::load(&room)
                .unwrap()
                .idle_regeneration
        );
        assert_eq!(
            crate::policy::PolicyState::load(&room).unwrap(),
            Default::default()
        );
        crate::recovery::live_start(&mut room).unwrap();
        assert!(!matches!(
            crate::recovery::load(&room).unwrap(),
            crate::recovery::RecoveryState::Used { .. }
        ));
    }
}

#[tokio::test]
async fn import_removes_state_that_belongs_only_to_the_previous_world() -> Result<()> {
    let source = cluster();
    let imported = import_directory(source.path()).await;
    let target = cluster();
    let state = target.path().join(crate::files::STATE_FILE);
    fs::write(
        &state,
        r#"{"recovery":{"phase":"used","shards":["Surface"]}}"#,
    )?;
    imported.apply(target.path(), ImportLevel::Data)?;
    assert!(!state.exists());
    Ok(())
}

#[tokio::test]
async fn apply_import_rejects_oversized_reencoded_state_before_replacing_saves() -> Result<()> {
    let source = cluster();
    let imported = import_directory(source.path()).await;
    let target = cluster();
    drop(RoomLock::try_acquire(target.path())?);
    // Re-encoding 1e1 as 1e+1 adds more bytes than removing the recovery field saves.
    let mut state = format!(
        r#"{{"recovery":{{"phase":"clear"}},"numbers":[{}],"padding":""#,
        ["1e1"; 32].join(",")
    );
    state.push_str(&"x".repeat(crate::files::MAX_FILE_BYTES - state.len() - 2));
    state.push_str("\"}");
    fs::write(target.path().join(crate::files::STATE_FILE), state)?;
    assert_apply_rejected(
        &imported,
        target.path(),
        ImportLevel::Runtime,
        "room state JSON exceeds the byte limit",
    );
    Ok(())
}

#[tokio::test]
async fn apply_import_rejects_busy_invalid_and_unsafe_destinations_without_replacing_saves() {
    let source = cluster();
    let imported = import_directory(source.path()).await;
    let target = cluster();
    let lock = RoomLock::try_acquire(target.path()).unwrap();
    assert_apply_rejected(&imported, target.path(), ImportLevel::Runtime, "busy");
    drop(lock);
    let holder = tempfile::tempdir().unwrap();
    assert!(
        imported
            .apply(holder.path().join("missing"), ImportLevel::Runtime)
            .is_err()
    );
    assert!(!holder.path().join("missing").exists());

    std::os::unix::fs::symlink(holder.path(), target.path().join("mods/unsafe")).unwrap();
    assert_apply_rejected(&imported, target.path(), ImportLevel::Runtime, "symlink");
    fs::remove_file(target.path().join("mods/unsafe")).unwrap();
    assert_eq!(fs::read_dir(holder.path()).unwrap().count(), 0);

    add_secondary(target.path());
    assert_apply_rejected(
        &imported,
        target.path(),
        ImportLevel::Runtime,
        "same number",
    );
}

#[tokio::test]
async fn templates_round_trip_to_new_rooms_and_cannot_replace_existing_worlds() {
    let source = cluster();
    let target = cluster();
    drop(RoomLock::try_acquire(target.path()).unwrap());
    let save = source.path().join("forest/save");
    fs::remove_dir_all(&save).unwrap();
    fs::create_dir(&save).unwrap();
    for index in [None, Some("server={}"), Some("server={},session_id=\"\"")] {
        if let Some(fields) = index {
            fs::write(save.join("shardindex"), format!("return {{{fields}}}")).unwrap();
        }
        let archive = compress_room(source.path(), 1, &options()).await;
        let template = import_cluster(ImportSource::Archive(archive.file))
            .await
            .unwrap();
        let parent = tempfile::tempdir().unwrap();
        let room = parent.path().join("new");
        template.save(&room).unwrap();
        assert!(room.join("forest/server.ini").is_file());
        assert!(!room.join("forest/save/session").exists());
        assert_apply_rejected(
            &template,
            target.path(),
            ImportLevel::Runtime,
            "no game saves",
        );
    }
}

#[tokio::test]
async fn incomplete_worlds_are_rejected_before_export_and_import() {
    for (path, contents, with_index) in [
        ("recipebook", b"recipe".as_slice(), true),
        (
            "session/0123456789ABCDEF/0000000001.meta",
            b"metadata",
            true,
        ),
        (
            "session/0123456789ABCDEF/KU_ABCDEFG__/0000000001",
            b"player",
            true,
        ),
        ("session/0123456789ABCDEF/0000000001", b"", true),
        ("session/FEDCBA9876543210/0000000001", b"other world", true),
        ("session/0123456789ABCDEF/0000000001", b"world", false),
    ] {
        let source = cluster();
        let save = source.path().join("forest/save");
        let index = fs::read(save.join("shardindex")).unwrap();
        fs::remove_dir_all(&save).unwrap();
        let partial = save.join(path);
        fs::create_dir_all(partial.parent().unwrap()).unwrap();
        fs::write(partial, contents).unwrap();
        if with_index {
            fs::write(save.join("shardindex"), index).unwrap();
        }
        let reader = RoomReader::open(source.path()).unwrap();
        let export = prepare(&reader, 1, &options()).err().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let output = destination.path().join("new");
        let import = import_to(
            ImportSource::Archive(zip_archive(&tree(source.path()))),
            output.clone(),
        )
        .await
        .unwrap_err();
        let expected = if with_index {
            "world snapshot"
        } else {
            "no active session"
        };
        for error in [export, import] {
            assert!(format!("{error:#}").contains(expected), "{error:#}");
        }
        assert!(!output.exists());
    }
}

#[tokio::test]
async fn malformed_source_directories_leave_the_destination_intact() {
    let target = cluster();
    add_secondary(target.path());
    fs::write(
        target
            .path()
            .join("forest/save/session/0123456789ABCDEF/0000000050"),
        b"original 50",
    )
    .unwrap();
    let before = tree(target.path());
    for bad in [
        "forest/save/session/0123456789ABCDEF/0000000054",
        "forest/modoverrides.lua",
        "underground/server.ini",
    ] {
        let source = cluster();
        add_secondary(source.path());
        let path = source.path().join(bad);
        if path.exists() {
            fs::remove_file(&path).unwrap();
        }
        fs::create_dir(&path).unwrap();
        let reader = RoomReader::open(source.path()).unwrap();
        let error = prepare(&reader, 1, &options()).err().unwrap();
        assert!(format!("{error:#}").contains(bad), "{error:#}");

        // Both an explicit empty directory and a child's implicit parent occupy this name.
        let entries = tree(source.path());
        let mut zip = ZipWriter::new(memory_file().unwrap());
        zip.add_directory(bad, SimpleFileOptions::default())
            .unwrap();
        for (name, bytes) in &entries {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        fs::write(path.join("child"), b"extra").unwrap();
        for input in [
            ImportSource::Path(source.path().into()),
            ImportSource::Archive(zip.finish().unwrap()),
            ImportSource::Archive(zip_archive(&tree(source.path()))),
        ] {
            let error = import_cluster(input)
                .await
                .and_then(|source| source.apply(target.path(), ImportLevel::Runtime))
                .err()
                .unwrap();
            assert!(format!("{error:#}").contains(bad), "{error:#}");
            assert_eq!(tree(target.path()), before);
        }
    }
}

#[tokio::test]
async fn native_progress_markers_and_local_world_history_prevent_empty_exports() {
    let source = cluster();
    let save = source.path().join("forest/save");
    fs::remove_dir_all(&save).unwrap();
    fs::create_dir(&save).unwrap();
    let reader = RoomReader::open(source.path()).unwrap();
    for name in ["shardindex_time", "saveindex"] {
        fs::write(save.join(name), b"native").unwrap();
        let export = prepare(&reader, 1, &options()).err().unwrap();
        assert!(format!("{export:#}").contains(name), "{export:#}");
        for input in [
            ImportSource::Path(source.path().into()),
            ImportSource::Archive(zip_archive(&tree(source.path()))),
        ] {
            let error = import_cluster(input).await.err().unwrap();
            assert!(format!("{error:#}").contains(name), "{error:#}");
        }
        fs::remove_file(save.join(name)).unwrap();
    }
    let state = serde_json::json!({"policy_state":{"closed_activity":{
        "sessions":{"forest":"PREVIOUS"}, "last_active_at":"2026-01-02T00:00:00Z"
    }}});
    fs::write(
        source.path().join(crate::files::STATE_FILE),
        state.to_string(),
    )
    .unwrap();
    let error = prepare(&reader, 1, &options()).err().unwrap();
    assert!(
        format!("{error:#}").contains("previously observed world PREVIOUS"),
        "{error:#}"
    );
    let error = import_cluster(ImportSource::Path(source.path().into()))
        .await
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains("previously observed world PREVIOUS"),
        "{error:#}"
    );
}

#[tokio::test]
async fn a_local_recovery_record_remembers_a_missing_or_newer_world() {
    let source = cluster();
    let reader = RoomReader::open(source.path()).unwrap();
    let save = source.path().join("forest/save");
    let session = "0123456789ABCDEF";
    let directory = save.join("session").join(session);
    fs::rename(directory.join("0000000001"), directory.join("0000000052")).unwrap();
    let saved = |id: u64| {
        serde_json::json!({"session_id":session,"snapshot_id":id,
        "world_file":format!("session/{session}/{id:010}")})
    };
    let files = serde_json::json!({"forest":{
        "session_id":session, "world_file":saved(54)["world_file"], "sha256":"ab".repeat(32)
    }});
    let state = source.path().join(crate::files::STATE_FILE);
    let pinned = serde_json::json!({"phase":"pinned","target":{"snapshot_id":52,"shards":{"forest":{
        "original":saved(54),"target":saved(52),"before":"1".repeat(64),"after":"2".repeat(64)
    }}}});
    for recovery in [
        serde_json::json!({"phase":"observed","files":files}),
        serde_json::json!({"phase":"confirmed","files":files,"rollback_before":54}),
    ] {
        fs::write(
            &state,
            serde_json::json!({"recovery":recovery,"policy_state":{"mods":"unrelated damage"}})
                .to_string(),
        )
        .unwrap();
        let export = prepare(&reader, 1, &options()).err().unwrap();
        let import = import_cluster(ImportSource::Path(source.path().into()))
            .await
            .err()
            .unwrap();
        for error in [export, import] {
            assert!(format!("{error:#}").contains("0000000054"), "{error:#}");
            assert!(format!("{error:#}").contains("0000000052"), "{error:#}");
        }
    }
    // The sidecar belongs to the source host. A portable archive can legitimately contain only 52.
    let portable = import_cluster(ImportSource::Archive(zip_archive(&tree(source.path()))))
        .await
        .unwrap();
    assert!(
        portable
            .files()
            .contains_key(Path::new("forest/save/session/0123456789ABCDEF/0000000052"))
    );
    fs::write(&state, serde_json::json!({"recovery":pinned}).to_string()).unwrap();
    assert!(prepare(&reader, 1, &options()).is_ok());
    let mut extra_shard = pinned.clone();
    extra_shard["target"]["shards"]["underground"] = pinned["target"]["shards"]["forest"].clone();
    fs::write(
        &state,
        serde_json::json!({"recovery":extra_shard}).to_string(),
    )
    .unwrap();
    let export = prepare(&reader, 1, &options()).err().unwrap();
    let import = import_cluster(ImportSource::Path(source.path().into()))
        .await
        .err()
        .unwrap();
    for error in [export, import] {
        assert!(format!("{error:#}").contains("shard topology"), "{error:#}");
    }
    fs::write(&state, serde_json::json!({"recovery":pinned}).to_string()).unwrap();
    fs::rename(directory.join("0000000052"), directory.join("0000000054")).unwrap();
    let export = prepare(&reader, 1, &options()).err().unwrap();
    let import = import_cluster(ImportSource::Path(source.path().into()))
        .await
        .err()
        .unwrap();
    for error in [export, import] {
        assert!(
            format!("{error:#}").contains("0123456789ABCDEF/0000000052"),
            "{error:#}"
        );
    }
}

#[tokio::test]
async fn retiring_a_failed_shard_keeps_its_saved_world_accounted_for() {
    let source = cluster();
    add_secondary(source.path());
    let cave = source.path().join("underground");
    fs::remove_file(cave.join("server.ini")).unwrap();
    let session = "FEDCBA9876543210";
    let directory = cave.join("save/session").join(session);
    fs::write(directory.join("0000000001"), b"older").unwrap();
    fs::write(
        source.path().join(crate::files::STATE_FILE),
        serde_json::json!({"recovery":{"phase":"observed","files":{"underground":{
            "session_id":session, "world_file":format!("session/{session}/0000000002"),
            "sha256":"ab".repeat(32)
        }}}})
        .to_string(),
    )
    .unwrap();
    let reader = RoomReader::open(source.path()).unwrap();
    prepare(&reader, 1, &options()).unwrap();
    fs::remove_file(directory.join("0000000002")).unwrap();
    let export = prepare(&reader, 1, &options()).err().unwrap();
    let import = import_cluster(ImportSource::Path(source.path().into()))
        .await
        .err()
        .unwrap();
    for error in [export, import] {
        assert!(
            format!("{error:#}").contains("FEDCBA9876543210/0000000002"),
            "{error:#}"
        );
    }
}

#[tokio::test]
async fn configured_shards_keep_names_used_by_archive_metadata() {
    for name in ["__MACOSX", "Thumbs.db"] {
        let source = cluster();
        add_secondary(source.path());
        fs::rename(source.path().join("underground"), source.path().join(name)).unwrap();
        let archive = compress_room(source.path(), 1, &options()).await;
        for input in [
            ImportSource::Path(source.path().into()),
            ImportSource::Archive(zip_archive(&tree(source.path()))),
            ImportSource::Archive(archive.into_file()),
        ] {
            let imported = import_cluster(input).await.unwrap();
            assert_eq!(imported.configuration().data().shards.len(), 2);
            let world = Path::new(name).join("save/session/FEDCBA9876543210/0000000002");
            assert_eq!(imported.files()[&world], CAVE);
        }
    }
}

#[tokio::test]
async fn imports_check_the_latest_native_world_snapshot() {
    for (name, bytes, keep_older, accepted) in [
        ("0000000002", b"".as_slice(), true, false),
        ("1", b"world", false, false),
        ("000000001", b"world", false, false),
        ("0000000000", b"world", false, false),
        ("9007199254740991", b"world", false, false),
        ("4294967296", b"world", true, false),
        ("9999999999", b"world", true, false),
        ("4294967295", b"world", true, true),
    ] {
        let source = cluster();
        let session = source.path().join("forest/save/session/0123456789ABCDEF");
        if !keep_older {
            fs::remove_dir_all(&session).unwrap();
            fs::create_dir(&session).unwrap();
        }
        fs::write(session.join(name), bytes).unwrap();
        let destination = tempfile::tempdir().unwrap();
        let room = destination.path().join("new");
        let result = import_to(ImportSource::Path(source.path().into()), room.clone()).await;
        assert_eq!(result.is_ok(), accepted, "{name}: {result:?}");
        if accepted {
            assert_eq!(
                fs::read(room.join("forest/save/session/0123456789ABCDEF").join(name)).unwrap(),
                bytes
            );
        } else {
            assert!(!room.exists());
        }
    }
}

fn named_world(name: &str) -> Vec<u8> {
    let world = std::str::from_utf8(FOREST).unwrap();
    world
        .replace("ents={}", &format!("ents={{}},name='{name}'"))
        .into_bytes()
}

fn mapping_room(shards: &[(&str, Option<u64>)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let shards: BTreeMap<_, _> = shards
        .iter()
        .enumerate()
        .map(|(position, (name, id))| {
            (
                *name,
                serde_json::json!({"settings": {"name": name, "id": id, "is_master": position == 0,
            "server_port": 11000 + position, "master_server_port": 28000 + position}}),
            )
        })
        .collect();
    let configuration = ClusterConfig::from_value(serde_json::json!({"settings":{"shard_enabled":true,"master_ip":"127.0.0.1","cluster_key":"mapping-fixture"},"shards":shards})).unwrap();
    for (path, text) in configuration.files().unwrap() {
        let path = root.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    for name in shards.keys() {
        let save = root.path().join(name).join("save");
        fs::create_dir_all(save.join("session/0123456789ABCDEF")).unwrap();
        fs::write(
            save.join("session/0123456789ABCDEF/0000000001"),
            named_world(name),
        )
        .unwrap();
        fs::write(save.join("shardindex"), b"KLEI     1 return {session_id=\"0123456789ABCDEF\",world={options={id=\"CUSTOM\",name=\"world\",desc=\"\",location=\"forest\",overrides={task_set=\"default\"}}},server={},enabled_mods={}}").unwrap();
    }
    drop(RoomLock::try_acquire(root.path()).unwrap());
    root
}

#[tokio::test]
async fn unknown_shard_ids_round_trip_and_known_ids_take_priority_over_names() {
    let source = mapping_room(&[("Master", None), ("East", None), ("West", None)]);
    let imported = import_directory(source.path()).await;
    let parent = tempfile::tempdir().unwrap();
    let saved = parent.path().join("new");
    imported.save(&saved).unwrap();
    let imported = import_directory(&saved).await;
    assert!(imported.configuration().resolved()["shards"]["East"]["settings"]["id"].is_null());
    let target = mapping_room(&[
        ("Surface", Some(1)),
        ("BelowEast", Some(3)),
        ("BelowWest", Some(2)),
    ]);
    assert_apply_rejected(&imported, target.path(), ImportLevel::Data, "cannot match");

    let source = mapping_room(&[("Master", Some(1)), ("East", Some(2)), ("West", Some(3))]);
    let imported = import_directory(source.path()).await;
    let target = mapping_room(&[("Master", None), ("East", Some(3)), ("West", Some(2))]);
    imported.apply(target.path(), ImportLevel::Data).unwrap();
    assert_eq!(
        fs::read(
            target
                .path()
                .join("East/save/session/0123456789ABCDEF/0000000001")
        )
        .unwrap(),
        named_world("West")
    );
    assert_eq!(
        fs::read(
            target
                .path()
                .join("West/save/session/0123456789ABCDEF/0000000001")
        )
        .unwrap(),
        named_world("East")
    );
}

#[tokio::test]
async fn keeping_destination_settings_requires_the_known_source_shard_id() {
    let source = mapping_room(&[("Master", Some(1)), ("Caves", Some(4))]);
    let imported = import_directory(source.path()).await;
    for target_id in [Some(2), None] {
        let target = mapping_room(&[("Surface", None), ("Caves", target_id)]);
        for level in [ImportLevel::Data, ImportLevel::Runtime] {
            assert_apply_rejected(&imported, target.path(), level, "requires SHARD.id = 4");
        }
        let config = imported.apply(target.path(), ImportLevel::All).unwrap();
        assert_eq!(config.resolved()["shards"]["Caves"]["settings"]["id"], 4);
    }
}

#[tokio::test]
async fn apply_import_only_parses_runtime_configuration_when_preserving_it() {
    let source = cluster();
    let imported = import_directory(source.path()).await;
    for level in [ImportLevel::Runtime, ImportLevel::All] {
        let target = cluster();
        fs::write(
            target.path().join("forest/worldgenoverride.lua"),
            b"return {overrides={day='onlynight'}}",
        )
        .unwrap();
        fs::write(
            target.path().join("forest/leveldataoverride.lua"),
            b"return unsupported_dynamic_options()",
        )
        .unwrap();
        fs::write(
            target.path().join("mods/dedicated_server_mods_setup.lua"),
            b"for _, id in ipairs(downloads) do ServerModSetup(id) end",
        )
        .unwrap();
        drop(RoomLock::try_acquire(target.path()).unwrap());
        let before = tree(target.path());
        assert!(imported.apply(target.path(), ImportLevel::Data).is_err());
        assert_eq!(tree(target.path()), before);
        let effective = imported.apply(target.path(), level).unwrap();
        assert_eq!(
            effective.resolved(),
            ClusterConfig::load(&RoomReader::open(target.path()).unwrap())
                .unwrap()
                .resolved()
        );
        assert_eq!(
            fs::read(target.path().join("forest/worldgenoverride.lua")).unwrap(),
            imported.files()[Path::new("forest/worldgenoverride.lua")]
        );
        assert!(!target.path().join("forest/leveldataoverride.lua").exists());
    }
}

fn saved_room_with_mode(mode: &str) -> TempDir {
    let source = mapping_room(&[("Master", Some(1))]);
    if mode != "survival" {
        fs::write(
            source.path().join("cluster.ini"),
            format!("[GAMEPLAY]\ngame_mode = {mode}\n"),
        )
        .unwrap();
    }
    if matches!(mode, "lavaarena" | "quagmire") {
        fs::write(
            source.path().join("Master/leveldataoverride.lua"),
            format!(
                "return {{id=\"{}\",name=\"event\",desc=\"\",location=\"{mode}\",overrides={{task_set=\"{mode}_taskset\"}}}}",
                mode.to_uppercase()
            ),
        )
        .unwrap();
    }
    source
}

#[tokio::test]
async fn applying_worlds_checks_the_event_game_mode_that_the_destination_keeps() {
    for (from, to, compatible) in [
        ("lavaarena", "quagmire", false),
        ("quagmire", "survival", false),
        ("survival", "lavaarena", false),
        ("survival", "endless", true),
        ("custom", "survival", true),
    ] {
        let source = saved_room_with_mode(from);
        let target = saved_room_with_mode(to);
        let replaced = ExportOptions {
            configuration: Some(
                ClusterConfig::load(&RoomReader::open(target.path()).unwrap())
                    .unwrap()
                    .into(),
            ),
            ..options()
        };
        let source_reader = RoomReader::open(source.path()).unwrap();
        assert_eq!(
            prepare(&source_reader, 1, &replaced).is_ok(),
            compatible,
            "{from} to {to}"
        );
        let imported = import_directory(source.path()).await;
        for level in [ImportLevel::Data, ImportLevel::Runtime] {
            if compatible {
                let result = imported.apply(target.path(), level).unwrap();
                assert_eq!(result.resolved()["settings"]["game_mode"], to);
            } else {
                assert_apply_rejected(&imported, target.path(), level, "level all");
            }
        }
        let result = imported.apply(target.path(), ImportLevel::All).unwrap();
        assert_eq!(result.resolved()["settings"]["game_mode"], from);
    }
}

#[tokio::test]
async fn event_rooms_restore_running_worlds_and_keep_independent_progress_after_reset() {
    for (mode, progress) in [
        ("quagmire", "recipebook"),
        ("lavaarena", "reforged_exp_server"),
    ] {
        let source = saved_room_with_mode(mode);
        let imported = import_directory(source.path()).await;
        for level in [ImportLevel::Runtime, ImportLevel::All] {
            let holder = tempfile::tempdir().unwrap();
            let target = holder.path().join("room");
            imported.save(&target).unwrap();
            let effective = imported.apply(&target, level).unwrap();
            assert_eq!(effective.resolved()["settings"]["game_mode"], mode);
            assert_eq!(
                effective.resolved(),
                ClusterConfig::load(&RoomReader::open(&target).unwrap())
                    .unwrap()
                    .resolved()
            );
        }
        let save = source.path().join("Master/save");
        fs::remove_dir_all(save.join("session")).unwrap();
        fs::write(save.join("shardindex"), b"return {server={}}").unwrap();
        fs::write(save.join(progress), b"persistent event progress").unwrap();
        let archive = compress_room(source.path(), 1, &options()).await;
        let directory = tempfile::tempdir().unwrap();
        let restored = directory.path().join("new");
        import_to(ImportSource::Archive(archive.file), restored.clone())
            .await
            .unwrap();
        assert_eq!(
            fs::read(restored.join("Master/save").join(progress)).unwrap(),
            b"persistent event progress"
        );
    }
}

#[tokio::test]
async fn apply_import_cleans_read_only_discarded_directories_after_success_and_rejection() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let source = cluster();
    let imported = import_directory(source.path()).await;
    for rejected in [false, true] {
        let holder = tempfile::tempdir().unwrap();
        let target = holder.path().join("room");
        imported.save(&target).unwrap();
        let world = target.join("forest/save/session/0123456789ABCDEF/0000000001");
        fs::write(&world, b"existing world").unwrap();
        let cache = target.join("mods/aaa");
        fs::create_dir(&cache).unwrap();
        let file = cache.join("modmain.lua");
        fs::write(&file, b"return {}").unwrap();
        let inode = fs::metadata(&file).unwrap().ino();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o555)).unwrap();
        if rejected {
            std::os::unix::fs::symlink(&file, target.join("mods/zzz")).unwrap();
        }
        let result = imported.apply(&target, ImportLevel::Data);
        assert_eq!(result.is_err(), rejected, "{result:?}");
        assert_eq!(
            fs::read(&world).unwrap(),
            if rejected {
                b"existing world".as_slice()
            } else {
                FOREST
            }
        );
        assert_eq!(
            fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
            0o555
        );
        assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
        assert_eq!(fs::read(&file).unwrap(), b"return {}");
        assert_eq!(fs::read_dir(holder.path()).unwrap().count(), 1);
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[tokio::test]
async fn apply_import_discards_only_a_stale_agent_socket() {
    let source = cluster();
    let imported = import_directory(source.path()).await;
    let holder = tempfile::tempdir().unwrap();
    let target = holder.path().join("room");
    imported.save(&target).unwrap();
    let socket = target.join(crate::files::AGENT_SOCKET);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let error = imported.apply(&target, ImportLevel::Data).unwrap_err();
    assert!(error.to_string().contains("socket is still active"));
    assert!(socket.exists());
    assert_eq!(fs::read_dir(holder.path()).unwrap().count(), 1);
    drop(listener);
    imported.apply(&target, ImportLevel::Data).unwrap();
    assert!(!socket.exists());

    let other = target.join("unrelated.sock");
    drop(std::os::unix::net::UnixListener::bind(&other).unwrap());
    assert!(
        imported
            .apply(&target, ImportLevel::Data)
            .unwrap_err()
            .to_string()
            .contains("special file")
    );
    assert!(other.exists());
    assert_eq!(fs::read_dir(holder.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn import_is_in_memory_and_each_parse_gets_a_fresh_shared_key() {
    let source = cluster();
    add_secondary(source.path());
    fs::rename(
        source.path().join("forest"),
        source.path().join("Surface One"),
    )
    .unwrap();
    let before = tree(source.path());
    let first = import_directory(source.path()).await;
    let second = import_directory(source.path()).await;
    assert_eq!(tree(source.path()), before);
    for name in ["cluster_token", "adminlist", "whitelist", "blocklist"] {
        assert!(first.files()[&PathBuf::from(format!("{name}.txt"))].is_empty());
    }
    let config = first.configuration().resolved();
    assert_ne!(
        config["settings"]["cluster_key"],
        second.configuration().resolved()["settings"]["cluster_key"]
    );
    assert_eq!(
        config["shards"]["Surface One"]["settings"]["is_master"],
        true
    );
    assert_eq!(
        config["shards"]["underground"]["settings"]["encode_user_path"],
        false
    );
    assert_eq!(
        first.files()
            [Path::new("underground/save/session/FEDCBA9876543210/KU_ABCDEFG__/0000000002")],
        b"cave-player\0\xff"
    );
    let destination = tempfile::tempdir().unwrap();
    for name in ["first", "second"] {
        let path = destination.path().join(name);
        first.save(&path).unwrap();
        assert_eq!(
            ClusterConfig::load(&RoomReader::open(&path).unwrap())
                .unwrap()
                .resolved(),
            first.configuration().resolved()
        );
        assert_eq!(
            tree(&path),
            first
                .files()
                .iter()
                .map(|(path, bytes)| (path.to_str().unwrap().into(), bytes.clone()))
                .collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
async fn native_import_checks_explicit_shard_topology_before_inferring_roles() {
    let source = cluster();
    add_secondary(source.path());
    fs::rename(
        source.path().join("underground"),
        source.path().join("Master"),
    )
    .unwrap();
    fs::write(source.path().join("Master/server.ini"), "").unwrap();
    fs::write(source.path().join("forest/server.ini"), "").unwrap();
    for (enabled, expected) in [(false, "shard_enabled"), (true, "is_master")] {
        fs::write(
            source.path().join("cluster.ini"),
            format!("[SHARD]\nshard_enabled = {enabled}\n"),
        )
        .unwrap();
        for input in [
            ImportSource::Path(source.path().into()),
            ImportSource::Archive(zip_archive(&tree(source.path()))),
        ] {
            let error = import_cluster(input).await.err().unwrap();
            assert!(format!("{error:#}").contains(expected), "{error:#}");
        }
    }
}

#[tokio::test]
async fn import_validates_inherited_settings_without_overriding_explicit_ini_values() -> Result<()>
{
    let import = |ini: &str, server: &str| {
        import_cluster(ImportSource::Archive(zip_archive(&[
            ("cluster.ini".into(), ini.as_bytes().to_vec()),
            ("Master/server.ini".into(), Vec::new()),
            (
                "Master/save/shardindex".into(),
                format!("return {{server={{{server}}}}}").into_bytes(),
            ),
        ])))
    };
    let slots = "[NETWORK]\nwhitelist_slots=20\n";
    assert!(crate::settings::ClusterSettings::parse(slots).is_err());
    let imported = import(slots, "max_players=32,online_mode=false,privacy_type=2").await?;
    let settings = imported.configuration().data().settings();
    assert_eq!(settings.whitelist_slots(), 20);
    assert_eq!(settings.max_players(), 32);
    assert!(settings.offline_cluster());
    assert!(settings.lan_only_cluster());

    let explicit = "[GAMEPLAY]\npvp=false\nmax_players=8\n[NETWORK]\noffline_cluster=false\nlan_only_cluster=true\n";
    for network in [
        "online_mode=false,privacy_type=0",
        "online_mode='private-value',privacy_type='private-value'",
    ] {
        let server = format!("max_players=65,pvp='private-value',{network}");
        let imported = import(explicit, &server).await?;
        let settings = imported.configuration().data().settings();
        assert_eq!(settings.max_players(), 8);
        assert!(!settings.pvp());
        assert!(!settings.offline_cluster());
        assert!(settings.lan_only_cluster());
    }

    for (ini, server, invalid) in [
        (slots, "max_players=16", "whitelist_slots"),
        (
            "[GAMEPLAY]\nmax_players=16\n[NETWORK]\nwhitelist_slots=20\n",
            "max_players=32",
            "whitelist_slots",
        ),
        (
            "[GAMEPLAY]\nmax_players=65\n",
            "max_players=32",
            "max_players",
        ),
        ("[GAMEPLAY]\npvp=false\n", "max_players=65", "max_players"),
        ("[GAMEPLAY]\nmax_players=8\n", "pvp='private-value'", "pvp"),
        (
            "[NETWORK]\nlan_only_cluster=true\n",
            "online_mode='private-value'",
            "online_mode",
        ),
        (
            "[NETWORK]\noffline_cluster=false\n",
            "privacy_type='private-value'",
            "privacy_type",
        ),
    ] {
        let error = import(ini, server).await.err().unwrap();
        let message = format!("{error:#}");
        assert!(message.contains(invalid), "{message}");
        assert!(!message.contains("private-value"));
    }
    Ok(())
}

#[tokio::test]
async fn client_import_counts_inherited_mods_toward_the_cluster_limit() -> Result<()> {
    let mut entries = Vec::new();
    let index = serde_json::json!({
        "server": {},
        "enabled_mods": {"local": {"config_data": {"flags": vec![true; lua::MAX_TOKENS / 8]}}}
    });
    for name in ["Master", "A", "B", "C", "D", "E", "F", "G"] {
        let source = if name == "Master" {
            crate::files::render_lua_table(&index)?
        } else {
            "return {server={}}".into()
        };
        entries.push((format!("{name}/save/shardindex"), source.into_bytes()));
        entries.push((
            format!("{name}/worldgenoverride.lua"),
            b"return {override_enabled=true,preset='SURVIVAL_TOGETHER'}".to_vec(),
        ));
    }
    let error = import_cluster(ImportSource::Archive(zip_archive(&entries)))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("complexity limit"), "{error:#}");
    Ok(())
}

#[tokio::test]
async fn native_import_preserves_empty_and_missing_shard_mod_lists() {
    let source = cluster();
    add_secondary(source.path());
    for removed in [false, true] {
        if removed {
            fs::remove_dir_all(source.path().join("underground/save")).unwrap();
            fs::remove_file(source.path().join("forest/modoverrides.lua")).unwrap();
        }
        let imported = import_directory(source.path()).await;
        let config = imported.configuration().resolved();
        for name in ["forest", "underground"] {
            let entries = &config["shards"][name]["mods"]["entries"];
            if name == "forest" && !removed {
                assert_eq!(entries["workshop-123"]["enabled"], true);
            } else {
                assert_eq!(*entries, serde_json::json!({}));
            }
        }
    }
}

#[tokio::test]
async fn importing_a_server_backup_uses_only_active_shards() {
    let source = cluster();
    add_secondary(source.path());
    fs::remove_file(source.path().join("underground/server.ini")).unwrap();
    fs::write(
        source.path().join("underground/save/server.ini"),
        b"old Mod data",
    )
    .unwrap();
    let zip = zip_archive(&tree(source.path()));
    // A retained index can exceed the configuration read limit after the shard is removed.
    let retired = source.path().join("underground/save/shardindex");
    File::options()
        .write(true)
        .open(&retired)
        .unwrap()
        .set_len(crate::files::MAX_FILE_BYTES as u64 + 1)
        .unwrap();
    for input in [
        ImportSource::Path(source.path().into()),
        ImportSource::Archive(zip),
    ] {
        let imported = import_cluster(input).await.unwrap();
        assert!(
            imported
                .files()
                .keys()
                .all(|path| !path.starts_with("underground"))
        );
        let target = cluster();
        let world = target
            .path()
            .join("forest/save/session/0123456789ABCDEF/0000000001");
        fs::write(&world, b"old snapshot").unwrap();
        imported.apply(target.path(), ImportLevel::Runtime).unwrap();
        assert_eq!(fs::read(world).unwrap(), FOREST);
    }
    assert!(retired.is_file());
}

#[tokio::test]
async fn import_ignores_room_markers_in_excluded_directories() {
    let source = cluster();
    for name in [
        "mods/workshop-999/server.ini",
        "mods/cluster.ini",
        "trash/1700000000_0123456789ABCDEF/server.ini",
        "Agreements/cluster.ini",
        "__MACOSX/cluster.ini",
        ".hidden/server.ini",
    ] {
        let path = source.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"ignored").unwrap();
    }
    let entries = tree(source.path());
    let wrapped = entries
        .iter()
        .map(|(path, bytes)| (format!("Room/{path}"), bytes.clone()))
        .collect::<Vec<_>>();
    for input in [
        ImportSource::Path(source.path().into()),
        ImportSource::Archive(zip_archive(&entries)),
        ImportSource::Archive(zip_archive(&wrapped)),
    ] {
        let imported = import_cluster(input).await.unwrap();
        assert_eq!(
            imported.configuration().resolved()["settings"]["cluster_name"],
            "Shared"
        );
        assert!(
            !imported
                .files()
                .contains_key(Path::new("mods/workshop-999/server.ini"))
        );
    }
}

#[tokio::test]
async fn native_transfers_reject_shards_named_for_game_storage() {
    let source = cluster();
    let marker = "trash/server.ini";
    fs::create_dir(source.path().join("trash")).unwrap();
    fs::write(source.path().join(marker), [0xff]).unwrap();
    let error = prepare(
        &RoomReader::open(source.path()).unwrap(),
        1,
        &ExportOptions {
            archive_root: Some("Room".into()),
            ..Default::default()
        },
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains(marker), "{error:#}");
    for input in [
        ImportSource::Path(source.path().into()),
        ImportSource::Archive(zip_archive(&tree(source.path()))),
    ] {
        let error = import_cluster(input).await.err().unwrap();
        assert!(error.to_string().contains(marker), "{error:#}");
    }
    fs::remove_file(source.path().join(marker)).unwrap();
    for marker in ["trash/server.ini", "banned_mods.txt/server.ini"] {
        fs::create_dir_all(source.path().join(marker)).unwrap();
        fs::write(source.path().join(marker).join("child"), b"").unwrap();
        let directory_error = import_cluster(ImportSource::Path(source.path().into()))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(directory_error.contains(marker));
        for prefix in ["", "download/"] {
            for explicit in [false, true] {
                let mut writer = ZipWriter::new(memory_file().unwrap());
                if explicit {
                    writer
                        .add_directory(format!("{prefix}{marker}/"), SimpleFileOptions::default())
                        .unwrap();
                }
                for (name, bytes) in tree(source.path()) {
                    writer
                        .start_file(format!("{prefix}{name}"), SimpleFileOptions::default())
                        .unwrap();
                    writer.write_all(&bytes).unwrap();
                }
                let archive = ImportSource::Archive(writer.finish().unwrap());
                assert_eq!(
                    import_cluster(archive).await.err().unwrap().to_string(),
                    directory_error
                );
            }
        }
        fs::remove_dir_all(source.path().join(marker)).unwrap();
    }
}

#[tokio::test]
async fn exported_wrappers_preserve_the_full_save_path_depth() {
    let source = cluster();
    let path = format!(
        "forest/save/session/0123456789ABCDEF/{}snapshot",
        "part/".repeat(11)
    );
    assert_eq!(Path::new(&path).components().count(), 16);
    fs::create_dir_all(source.path().join(&path).parent().unwrap()).unwrap();
    fs::write(source.path().join(&path), b"deep snapshot").unwrap();
    for name in ["Room", "mods", "console"] {
        let archive = compress_room(
            source.path(),
            7,
            &ExportOptions {
                archive_root: Some(name.into()),
                ..Default::default()
            },
        )
        .await;
        let imported = import_cluster(ImportSource::Archive(archive.into_file()))
            .await
            .unwrap();
        assert_eq!(imported.files()[Path::new(&path)], b"deep snapshot");
        let holder = tempfile::tempdir().unwrap();
        imported.save(holder.path().join(name)).unwrap();
        let from_directory = import_cluster(ImportSource::Path(holder.path().into()))
            .await
            .unwrap();
        assert_eq!(from_directory.files()[Path::new(&path)], b"deep snapshot");
    }
}

#[tokio::test]
async fn import_rejects_paths_that_cannot_be_saved() {
    let source = cluster();
    for path in [
        format!("forest/save/session/0123456789ABCDEF/{}", "x".repeat(256)),
        format!(
            "forest/save/session/0123456789ABCDEF/{}snapshot",
            "part/".repeat(13)
        ),
    ] {
        let mut entries = tree(source.path());
        entries.push((path, b"snapshot".to_vec()));
        let result = import_cluster(ImportSource::Archive(zip_archive(&entries))).await;
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn import_rejects_oversized_sevenz_header_before_allocating_it() -> Result<()> {
    let mut file = memory_file()?;
    let header_size = 128 * 1024 * 1024 + 1u64;
    let mut start_header = [0; 20];
    start_header[8..16].copy_from_slice(&header_size.to_le_bytes());
    let mut crc = flate2::Crc::new();
    crc.update(&start_header);
    file.write_all(b"7z\xbc\xaf\x27\x1c\x00\x04")?;
    file.write_all(&crc.sum().to_le_bytes())?;
    file.write_all(&start_header)?;
    file.set_len(32 + header_size)?;

    let error = import_cluster(ImportSource::Archive(file))
        .await
        .err()
        .unwrap();
    assert!(
        matches!(
            error.downcast_ref::<sevenz_turbo::Error>(),
            Some(sevenz_turbo::Error::EndHeaderTooLarge { .. })
        ),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn import_rejects_sevenz_deletion_entries_and_reparse_points() {
    for anti in [false, true] {
        let mut writer = ArchiveWriter::new(memory_file().unwrap()).unwrap();
        let mut entry = ArchiveEntry::new_file("Master/save/session/0123456789ABCDEF/link");
        entry.is_anti_item = anti;
        entry.has_windows_attributes = !anti;
        entry.windows_attributes = 0x400;
        writer
            .push_archive_entry(entry, (!anti).then_some(Cursor::new(b"reparse data")))
            .unwrap();
        let error = import_cluster(ImportSource::Archive(writer.finish().unwrap()))
            .await
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("links and deletion"),
            "{error:#}"
        );
    }
}

#[tokio::test]
async fn imports_rar4_and_solid_rar5_with_unicode_names_and_mixed_player_encoding() {
    // Own fixtures: RAR 6.23, a -ma4/-ma5 -m5 -md1m -mt1 -ts- -r; RAR5 adds -s.
    // World/player bytes are b"world\0\xff" * 4096 and b"player\0\xff" * 1024.
    for bytes in [
        include_bytes!("../../tests/fixtures/archives/room-rar4.rar").as_slice(),
        include_bytes!("../../tests/fixtures/archives/room-rar5.rar").as_slice(),
    ] {
        let mut file = memory_file().unwrap();
        file.write_all(bytes).unwrap();
        let imported = import_cluster(ImportSource::Archive(file)).await.unwrap();
        assert_eq!(
            imported.configuration().resolved()["settings"]["cluster_name"],
            "RAR fixture"
        );
        let session = Path::new("Surface One/save/session/0123456789ABCDEF");
        assert_eq!(
            imported.files()[&session.join("0000000001")],
            b"world\0\xff".repeat(4096)
        );
        assert_eq!(
            imported.files()[&session.join("KU_WRv6AVc8_/0000000001")],
            b"player\0\xff".repeat(1024)
        );
        assert_eq!(
            imported.files()[&session.join("世界.meta")],
            b"unicode metadata"
        );
    }
}

#[tokio::test]
async fn import_rejects_rar_volumes_including_the_last_one() {
    // Own fixtures: final volumes from RAR 6.24/7.23, a -r -ds -ma4/-ma5 -m0 -v8k.
    for bytes in [
        include_bytes!("../../tests/fixtures/archives/last-volume-rar4.rar").as_slice(),
        include_bytes!("../../tests/fixtures/archives/last-volume-rar5.rar").as_slice(),
    ] {
        let mut file = memory_file().unwrap();
        file.write_all(bytes).unwrap();
        let error = import_cluster(ImportSource::Archive(file))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("multipart RAR"), "{error:#}");
    }
}

#[tokio::test]
async fn rejects_rar_hardlinks_before_interpreting_the_room() {
    // Own fixture: RAR 7.23, a -ma5 -oh -ts-, with two names for one inode.
    let mut file = memory_file().unwrap();
    file.write_all(include_bytes!(
        "../../tests/fixtures/archives/links-rar5.rar"
    ))
    .unwrap();
    let error = import_cluster(ImportSource::Archive(file))
        .await
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("archive links are unsupported"),
        "{error:#}"
    );
}

#[tokio::test]
async fn import_uses_explicit_settings_and_rejects_ambiguous_master_roles() {
    let source = cluster();
    add_secondary(source.path());
    fs::write(
        source.path().join("cluster.ini"),
        "[NETWORK]\ncluster_name = Shared\n[SHARD]\nmaster_port = 10999\n",
    )
    .unwrap();
    fs::write(source.path().join("forest/server.ini"), "").unwrap();
    fs::write(source.path().join("underground/server.ini"), "").unwrap();
    fs::write(
        source.path().join("forest/worldgenoverride.lua"),
        "return {preset='SURVIVAL_TOGETHER', overrides={custom_density=0.25}}",
    )
    .unwrap();
    let imported = import_directory(source.path()).await;
    assert_eq!(
        imported.configuration().to_value()["shards"]["forest"]["world"]["overrides"]["kind"],
        "loaded_forest"
    );
    assert_eq!(
        imported.configuration().resolved()["shards"]["forest"]["settings"]["is_master"],
        true
    );
    assert_eq!(
        imported.configuration().resolved()["shards"]["forest"]["settings"]["server_port"],
        11000
    );
    fs::copy(
        source.path().join("forest/worldgenoverride.lua"),
        source.path().join("underground/worldgenoverride.lua"),
    )
    .unwrap();
    let ambiguous = import_cluster(ImportSource::Path(source.path().into()))
        .await
        .err()
        .unwrap();
    assert!(ambiguous.to_string().contains("master shard"));
    let secondary = "[SHARD]\nmaster_port = 11000\nid = 2\n";
    assert!(crate::settings::ShardSettings::parse(secondary).is_err());
    fs::write(source.path().join("forest/server.ini"), secondary).unwrap();
    fs::write(
        source.path().join("underground/server.ini"),
        "[SHARD]\nis_master = true\nmaster_port = 11000\n[NETWORK]\nserver_port = 12000\n",
    )
    .unwrap();
    let imported = import_directory(source.path()).await;
    let config = imported.configuration().resolved();
    assert_eq!(config["settings"]["cluster_name"], "Shared");
    assert_eq!(config["shards"]["forest"]["settings"]["is_master"], false);
    assert_eq!(config["shards"]["forest"]["settings"]["id"], 2);
    assert_eq!(config["shards"]["forest"]["settings"]["server_port"], 10999);
    assert_eq!(
        config["shards"]["underground"]["settings"]["is_master"],
        true
    );
    assert_eq!(
        config["shards"]["underground"]["settings"]["server_port"],
        12000
    );
    fs::write(
        source.path().join("forest/server.ini"),
        "[SHARD]\nmaster_port = 11000\nid = 1\n",
    )
    .unwrap();
    let error = import_cluster(ImportSource::Path(source.path().into()))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("secondary shards"), "{error:#}");
}

#[tokio::test]
async fn shard_index_encodings_select_the_same_session_and_settings() -> Result<()> {
    use crate::saves::{KleiEncoding, Save, encode_klei};

    let source = cluster();
    let room = Save::open(source.path()).await?;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("room.zip");
    let index = b"return {session_id='0123456789ABCDEF',server={max_players=32},world={}}";
    for encoding in [
        KleiEncoding::Plain,
        KleiEncoding::Klei1,
        KleiEncoding::Klei1D,
    ] {
        fs::write(
            source.path().join("forest/save/shardindex"),
            encode_klei(index, encoding)?,
        )?;
        assert_eq!(
            room.active_session("forest")?.as_deref(),
            Some("0123456789ABCDEF")
        );
        assert_eq!(room.config()?.settings.max_players(), 32);

        let mut input = zip_archive(&tree(source.path()));
        input.rewind()?;
        std::io::copy(&mut input, &mut File::create(&path)?)?;
        let imported = import_cluster(ImportSource::Path(path.clone())).await?;
        assert_eq!(imported.configuration().data().settings().max_players(), 32);
        let map = crate::maps::read_path(
            path.clone(),
            Some("forest".into()),
            None,
            Default::default(),
        )
        .await?;
        assert_eq!(map.origin.session.as_deref(), Some("0123456789ABCDEF"));
        assert_eq!(map.origin.snapshot_id, Some(1));
    }
    Ok(())
}

#[tokio::test]
async fn archive_generation_reads_native_settings_and_presets_without_progress() -> Result<()> {
    let source = cluster();
    add_secondary(source.path());
    custom_settings(source.path());
    let unused = "forest/save/world_presets/CUSTOM_冬 日.wgp";
    File::create(source.path().join(unused))?.set_len(crate::files::MAX_FILE_BYTES as u64 + 1)?;
    let save = crate::saves::Save::from_archive_config(zip_archive(&tree(source.path()))).await?;
    let config = save.config()?;
    assert_eq!(
        config.settings.cluster_key().as_deref(),
        Some("private-key")
    );
    assert!(config.shards["underground"].settings.encode_user_path());
    let files = save.files().unwrap();
    assert!(!files.contains_key(Path::new(unused)));
    assert_eq!(
        files[Path::new("forest/save/world_presets/CUSTOM_冬 日.wsp")],
        PRESET
    );
    assert!(!files.keys().any(|p| p.starts_with("forest/save/session")));
    assert!(!files.contains_key(Path::new("cluster_token.txt")));

    let invalid = zip_archive(&[
        ("Master/server.ini".into(), vec![]),
        ("Master/worldgenoverride.lua/child".into(), vec![]),
    ]);
    let error = crate::saves::Save::from_archive_config(invalid)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("worldgenoverride.lua must be a regular file")
    );
    Ok(())
}

#[tokio::test]
async fn map_from_archive_reads_only_the_selected_shards_world() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("room.zip");
    let mut archive = ZipWriter::new(File::create(&path)?);
    let options = SimpleFileOptions::default();
    let world =
        r#"return {map={width=1,height=1,tiles="VlJTTgABAAAAAQA=",world_tile_map={GRASS=1}}}"#;
    for (name, bytes) in [
        (
            "Slot/Master/modoverrides.lua",
            "local mods = {}; return mods",
        ),
        ("Slot/Caves/save/shardindex", "independently unreadable"),
        (
            "Slot/Master/save/shardindex",
            r#"return {server={},session_id="active"}"#,
        ),
        (
            "Slot/Master/save/session/stale/0000000009",
            "different session",
        ),
        ("Slot/Master/save/session/active/0000000002", world),
    ] {
        archive.start_file(name, options)?;
        archive.write_all(bytes.as_bytes())?;
    }
    archive.finish()?;

    let map = crate::maps::read_path(path, Some("Master".into()), None, Default::default()).await?;
    assert_eq!(map.origin.session.as_deref(), Some("active"));
    assert_eq!(map.origin.snapshot_id, Some(2));
    assert_eq!(map.tiles, [1]);
    Ok(())
}

#[tokio::test]
async fn zip_reads_only_selected_world_and_player_snapshots() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("room.zip");
    let options = SimpleFileOptions::default().compression_method(::zip::CompressionMethod::Stored);
    let session = "Master/save/session/0123456789ABCDEF";
    for corrupt in [1, 3] {
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        archive.start_file("Caves/save/shardindex", options)?;
        archive.write_all(br#"return {server={},session_id="FEDCBA9876543210"}"#)?;
        archive.start_file("Caves/save/session/FEDCBA9876543210/0000000006", options)?;
        archive.write_all(CAVE)?;
        archive.start_file("Master/save/shardindex", options)?;
        archive.write_all(br#"return {server={},session_id="0123456789ABCDEF"}"#)?;
        archive.start_file(format!("{session}/KU_mixedCase/0000000001"), options)?;
        archive.start_file(format!("{session}/KU_MixedCase/0000000001"), options)?;
        let old_player = archive.get_ref().unwrap().position() as usize;
        archive.write_all(b"old player")?;
        archive.start_file(format!("{session}/KU_MixedCase/0000000002"), options)?;
        archive.start_file(format!("{session}/{corrupt:010}"), options)?;
        let offset = archive.get_ref().unwrap().position() as usize;
        archive.write_all(FOREST)?;
        for (id, bytes) in [(5, b"return".as_slice()), (2, FOREST), (4, b"return {")] {
            archive.start_file(format!("{session}/{id:010}"), options)?;
            archive.write_all(bytes)?;
        }
        let mut bytes = archive.finish()?.into_inner();
        bytes[offset] ^= 1;
        bytes[old_player] ^= 1;
        fs::write(&path, bytes)?;
        let world = crate::saves::inspect_world(&path, Some("Master".into()), Some(2)).await?;
        assert_eq!(world.snapshot_id, Some(2));
        let players = crate::saves::list_players(&path, None, false).await?;
        assert_eq!(players.len(), 2);
        assert_eq!(players[0].userid, "KU_MixedCase");
        assert_eq!(players[1].userid, "KU_mixedCase");
        assert_eq!(
            players[0].player.state,
            crate::saves::PlayerSnapshotState::Despawned
        );
        assert_eq!(players[0].snapshot_count, 2);
        let inspection = crate::saves::inspect(&path).await;
        let result = crate::maps::read_path(
            path.clone(),
            Some("Master".into()),
            None,
            Default::default(),
        )
        .await;
        if corrupt == 1 {
            assert_eq!(result?.origin.snapshot_id, Some(2));
            let shards = inspection?.shards;
            assert_eq!(shards["Caves"].world.as_ref().unwrap().snapshot_id, Some(6));
            let summary = &shards["Master"];
            assert_eq!(summary.latest_snapshot_id, Some(5));
            assert_eq!(summary.snapshot_count, 4);
            assert_eq!(summary.world.as_ref(), Some(&world));
        } else {
            assert!(inspection.unwrap_err().to_string().contains("CRC"));
            let error = result.unwrap_err();
            assert!(error.to_string().contains("CRC"), "{error:#}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn only_import_checks_the_unused_tail_of_a_solid_block() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("room.7z");
    let mut writer = ArchiveWriter::new(File::create(&path)?)?;
    writer.set_content_methods(vec![sevenz_turbo::EncoderMethod::COPY.into()]);
    let marker = b"unrelated cache";
    finish_solid_archive(
        writer,
        &[
            (
                "Master/save/shardindex".into(),
                br#"return {server={},session_id="0123456789ABCDEF"}"#.to_vec(),
            ),
            (
                "Master/save/session/0123456789ABCDEF/0000000001".into(),
                FOREST.to_vec(),
            ),
            ("cache".into(), marker.to_vec()),
            ("tail".into(), b"tail".to_vec()),
        ],
    )?;
    let mut bytes = fs::read(&path)?;
    let offset = bytes
        .windows(marker.len())
        .position(|w| w == marker)
        .unwrap();
    bytes[offset] ^= 1;
    fs::write(&path, bytes)?;
    let world = crate::saves::inspect_world(&path, Some("Master".into()), None).await?;
    assert_eq!(world.snapshot_id, Some(1));
    let error = import_cluster((&path).into())
        .await
        .err()
        .context("accepted damaged cache")?;
    assert!(
        error
            .downcast_ref::<sevenz_turbo::Error>()
            .is_some_and(sevenz_turbo::Error::has_checksum_mismatch),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn solid_archive_falls_back_by_snapshot_number_only_past_incomplete_worlds() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("room.7z");
    let session = "Slot/Master/save/session/0123456789ABCDEF";
    let mut entries = vec![
        (
            "Slot/Master/save/shardindex".into(),
            br#"return {server={},session_id="0123456789ABCDEF"}"#.to_vec(),
        ),
        (format!("{session}/0000000009"), b"return".to_vec()),
        (
            format!("{session}/0000000007"),
            b"local savedata={".to_vec(),
        ),
        (format!("{session}/0000000008"), b"return {".to_vec()),
    ];
    let write =
        |entries: &[_]| finish_solid_archive(ArchiveWriter::new(File::create(&path)?)?, entries);
    let read = |snapshot| {
        crate::maps::read_path(
            path.clone(),
            Some("Master".into()),
            snapshot,
            Default::default(),
        )
    };
    write(&entries)?;
    let error = read(None).await.unwrap_err();
    assert!(
        error.to_string().contains("no complete world snapshot"),
        "{error:#}"
    );

    entries.extend([
        (format!("{session}/0000000002"), FOREST.to_vec()),
        (format!("{session}/0000000004"), b"broken".to_vec()),
        (
            format!("{session}/KU_ABCDEFG__/0000000006"),
            b"player".to_vec(),
        ),
        (
            "Slot/Master/save/session/stale/0000000006".into(),
            b"stale".to_vec(),
        ),
        (format!("{session}/0000000005"), FOREST.to_vec()),
    ]);
    write(&entries)?;
    assert_eq!(read(None).await?.origin.snapshot_id, Some(5));
    let summary = &crate::saves::inspect(&path).await?.shards["Master"];
    assert_eq!(summary.player_count, 1);
    assert_eq!(summary.world.as_ref().unwrap().snapshot_id, Some(5));
    assert_eq!(read(Some(2)).await?.origin.snapshot_id, Some(2));
    let error = read(Some(7)).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("missing or incomplete world snapshot"),
        "{error:#}"
    );

    for (name, expected) in [
        ("0000000006", "snapshot 0000000006"),
        ("0000000006/child", "must be a regular archive file"),
    ] {
        entries.push((format!("{session}/{name}"), b"broken".to_vec()));
        write(&entries)?;
        let error = read(None).await.unwrap_err();
        assert!(error.to_string().contains(expected), "{error:#}");
        let error = crate::saves::inspect(&path).await.unwrap_err();
        assert!(error.to_string().contains("/0000000006"), "{error:#}");
        entries.pop();
    }
    Ok(())
}

#[tokio::test]
async fn imports_sevenz_lzma_lzma2_and_zstandard() {
    use sevenz_turbo::encoder_options::{LzmaOptions, ZstandardOptions};
    let source = cluster();
    let entries = tree(source.path());
    for method in [
        LzmaOptions::default().into(),
        Lzma2Options::default().into(),
        ZstandardOptions::default().into(),
    ] {
        let mut writer = ArchiveWriter::new(memory_file().unwrap()).unwrap();
        writer.set_content_methods(vec![method]);
        let archive = finish_solid_archive(writer, &entries).unwrap();
        let imported = import_cluster(ImportSource::Archive(archive))
            .await
            .unwrap();
        assert_eq!(
            imported.files()[Path::new("forest/save/session/0123456789ABCDEF/0000000001")],
            FOREST
        );
        assert_eq!(
            imported.files()
                [Path::new("forest/save/session/0123456789ABCDEF/KU_ABCDEFG__/0000000001")],
            b"player\0\xff"
        );
    }
}

#[tokio::test]
async fn imports_native_directories_zip_and_exported_sevenz_with_the_same_rules() {
    for format in [
        "directory",
        "wrapper",
        "zip",
        "wrapped_zip",
        "solid_7z",
        "7z",
        "client_7z",
    ] {
        let source = cluster();
        add_secondary(source.path());
        custom_settings(source.path());
        let before = tree(source.path());
        let target = tempfile::tempdir().unwrap();
        let output = target.path().join("restored");
        let from_client = format == "client_7z";
        let input = match format {
            "directory" => ImportSource::Path(source.path().into()),
            "wrapper" => {
                fs::rename(source.path(), target.path().join("input")).unwrap();
                ImportSource::Path(target.path().into())
            }
            "zip" | "wrapped_zip" => {
                let entries = before
                    .iter()
                    .map(|(name, bytes)| {
                        (
                            if format == "wrapped_zip" {
                                format!("Cluster_7/{name}")
                            } else {
                                name.clone()
                            },
                            bytes.clone(),
                        )
                    })
                    .collect::<Vec<_>>();
                ImportSource::Archive(zip_archive(&entries))
            }
            "solid_7z" => {
                let writer = ArchiveWriter::new(memory_file().unwrap()).unwrap();
                ImportSource::Archive(finish_solid_archive(writer, &before).unwrap())
            }
            _ => {
                let options = if from_client {
                    ExportOptions {
                        client_compatible: true,
                        ..Default::default()
                    }
                } else {
                    options()
                };
                ImportSource::Archive(compress_room(source.path(), 7, &options).await.into_file())
            }
        };
        let configuration = import_to(input, output.clone()).await.unwrap();
        let topology = crate::configuration::discover(&output).unwrap();
        assert_eq!(topology.shards.len(), 2);
        let resolved = configuration.resolved();
        assert_eq!(resolved["token"], "");
        assert_eq!(
            resolved["settings"]["cluster_password"],
            serde_json::Value::Null
        );
        assert_eq!(
            resolved["settings"]["cluster_key"].as_str().unwrap().len(),
            64
        );
        let master = if from_client { "Master" } else { "forest" };
        let prefix = output.join(master);
        let presets = prefix.join("save/world_presets");
        assert_eq!(fs::read(presets.join("CUSTOM_冬 日.wsp")).unwrap(), PRESET);
        assert!(!presets.join("CUSTOM_冬 日.wgp").exists());
        assert!(!presets.join("preset").exists());
        assert_eq!(
            fs::read(prefix.join("save/session/0123456789ABCDEF/0000000001")).unwrap(),
            FOREST
        );
        assert_eq!(
            fs::read(prefix.join("save/session/0123456789ABCDEF/KU_ABCDEFG__/savelocation"))
                .unwrap(),
            b"\x81\0\0\0\x01\0\0\0\x02"
        );
        assert_eq!(
            fs::read(prefix.join("save/reforged_exp_server")).unwrap(),
            b"experience-progress\0\xff"
        );
        assert_eq!(
            resolved["shards"][master]["mods"]["entries"]["workshop-123"]["configuration_options"]
                ["difficulty"],
            "hard"
        );
        assert!(
            fs::read_to_string(output.join("mods/dedicated_server_mods_setup.lua"))
                .unwrap()
                .contains("123")
        );
        assert!(
            tree(&output)
                .iter()
                .all(|(_, bytes)| !String::from_utf8_lossy(bytes).contains("private-"))
        );
        assert!(!prefix.join("save/server_temp").exists());
        assert!(!output.join("mods/ugc").exists());
        if from_client {
            assert_eq!(
                resolved["shards"]["Caves"]["settings"]["encode_user_path"],
                false
            );
            assert_eq!(
                fs::read(
                    output.join("Caves/save/session/FEDCBA9876543210/KU_ABCDEFG__/0000000002")
                )
                .unwrap(),
                b"cave-player\0\xff"
            );
        }
        if format != "wrapper" {
            assert_eq!(tree(source.path()), before);
        }
        assert!(fs::read_dir(target.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".dst-import-")
        }));
    }
}

#[tokio::test]
async fn import_detects_client_configuration_and_restores_player_paths() {
    let players = [
        ("KU_ABCDEFGH_", "A7H8MC6JHT0H"),
        ("KU_abcdefgh_", "A7KIB6JQ56LB"),
        ("KU_WRv6AVc8_", "A7K1NP32JUC8"),
        ("KU_ABCDEFG__", "A7H8MC6JHT1V"),
        ("1234567890__", "1234567890__"),
    ];
    for (caves, encoded, custom) in [
        (false, false, false),
        (false, true, true),
        (true, false, false),
        (true, true, true),
    ] {
        let master = if custom { "Surface One" } else { "Master" };
        let secondary = if custom { "Lower World" } else { "Caves" };
        let input = tempfile::tempdir().unwrap();
        if custom {
            fs::write(
                input.path().join("cluster.ini"),
                "[NETWORK]\ncluster_name = Client room\n",
            )
            .unwrap();
        }
        let unused = input.path().join("Unused/save/session/old");
        fs::create_dir_all(&unused).unwrap();
        fs::write(unused.join("snapshot"), b"unattached save").unwrap();
        for name in if caves {
            vec![master, secondary]
        } else {
            vec![master]
        } {
            let encoded = if name == master { encoded } else { !encoded };
            let index = serde_json::json!({
                "session_id":"0123456789ABCDEF", "version":5,
                "world":{"options":{"id":if name == master {"SURVIVAL_TOGETHER"} else {"DST_CAVE"}, "name":"Client world", "desc":"Client description", "location":if name == master {"forest"} else {"cave"}, "overrides":{"day":"onlynight", "task_set":if name == master {"default"} else {"cave_default"}}}},
                "server":{"name":"Client room", "description":"Client world", "game_mode":"survival", "server_language":"zh", "max_players":8, "pvp":true, "online_mode":false, "privacy_type":3, "password":"private-password", "clan":{"id":"123"}, "encode_user_path":encoded},
                "enabled_mods": if name == master { serde_json::json!({"workshop-123":{"enabled":true,"configuration_options":{"difficulty":"hard"}}}) } else { serde_json::json!({}) },
            });
            let save = input.path().join(name).join("save");
            let session = save.join("session/0123456789ABCDEF");
            fs::create_dir_all(&session).unwrap();
            fs::write(
                save.join("shardindex"),
                format!("KLEI     1 return {}", lua::render_literal(&index).unwrap()),
            )
            .unwrap();
            fs::write(session.join("0000000001"), FOREST).unwrap();
            for (raw, path) in players {
                let player = session.join(if encoded { path } else { raw });
                fs::create_dir(&player).unwrap();
                fs::write(player.join("0000000001"), raw.as_bytes()).unwrap();
                fs::write(player.join("0000000001.meta"), b"player-meta\0\xff").unwrap();
                fs::write(player.join("savelocation"), b"location\0\xff").unwrap();
                fs::write(player.join(".DS_Store"), b"private-cache").unwrap();
            }
            fs::write(save.join("profile"), b"private-cache").unwrap();
        }
        let destination = tempfile::tempdir().unwrap();
        let output = destination.path().join("client");
        let source = if encoded {
            ImportSource::Path(input.path().into())
        } else {
            ImportSource::Archive(zip_archive(&tree(input.path())))
        };
        let config = import_to(source, output.clone()).await.unwrap().resolved();
        let topology = crate::configuration::discover(&output).unwrap();
        assert!(!output.join("Unused").exists());
        assert_eq!(topology.shards.len(), if caves { 2 } else { 1 });
        assert_eq!(config["settings"]["shard_enabled"], caves);
        assert_eq!(config["settings"]["cluster_name"], "Client room");
        assert_eq!(config["settings"]["cluster_language"], "zh");
        assert_eq!(config["settings"]["offline_cluster"], true);
        assert_eq!(config["settings"]["pvp"], true);
        assert_eq!(config["settings"]["max_players"], 8);
        for shard in topology.shards {
            assert_eq!(shard.name, if shard.master { master } else { secondary });
            let expected = &config["shards"][&shard.name];
            assert_eq!(expected["settings"]["name"], shard.name);
            assert_eq!(expected["settings"]["encode_user_path"], false);
            assert_eq!(expected["level"]["overrides"]["values"]["day"], "onlynight");
            assert_eq!(
                expected["mods"]["entries"]["workshop-123"]["configuration_options"]["difficulty"],
                "hard"
            );
            let index = RoomReader::open(&output)
                .unwrap()
                .read_lua_table(Path::new(&shard.name).join("save/shardindex"))
                .unwrap();
            assert_eq!(index["server"]["encode_user_path"], false);
            assert_eq!(index["server"]["privacy_type"], 0);
            assert!(index["server"].get("password").is_none());
            for (raw, _) in players {
                let player = output
                    .join(&shard.name)
                    .join("save/session/0123456789ABCDEF")
                    .join(raw);
                assert_eq!(fs::read(player.join("0000000001")).unwrap(), raw.as_bytes());
                assert_eq!(
                    fs::read(player.join("0000000001.meta")).unwrap(),
                    b"player-meta\0\xff"
                );
                assert_eq!(
                    fs::read(player.join("savelocation")).unwrap(),
                    b"location\0\xff"
                );
            }
        }
        if caves {
            let exported = contents(
                compress_room(
                    &output,
                    7,
                    &ExportOptions {
                        client_compatible: true,
                        ..Default::default()
                    },
                )
                .await,
            );
            for shard in ["Master", "Caves"] {
                for (raw, encoded) in players {
                    assert_eq!(
                        exported[&format!(
                            "Cluster_7/{shard}/save/session/0123456789ABCDEF/{encoded}/0000000001"
                        )],
                        raw.as_bytes()
                    );
                }
            }
        }
        assert!(
            tree(&output)
                .iter()
                .all(|(name, _)| !name.ends_with(".DS_Store") && !name.ends_with("profile"))
        );
    }
}

#[tokio::test]
async fn client_import_rejects_invalid_and_colliding_player_paths_before_writing() {
    let input = cluster();
    add_secondary(input.path());
    let entries = contents(
        compress_room(
            input.path(),
            7,
            &ExportOptions {
                client_compatible: true,
                ..Default::default()
            },
        )
        .await,
    );
    for (player, expected) in [
        ("KU_ABCDEFG__", "collide"),
        ("A7K1NP32JUC!", "encoded Klei ID"),
    ] {
        let mut entries: Vec<_> = entries.clone().into_iter().collect();
        entries.push((
            format!("Cluster_7/Master/save/session/0123456789ABCDEF/{player}/other-snapshot"),
            b"other-player".to_vec(),
        ));
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("restored");
        let error = import_to(ImportSource::Archive(zip_archive(&entries)), output.clone())
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains(expected), "{error}");
        assert!(!output.exists());
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}

#[test]
fn exports_check_actual_player_paths_on_an_encoded_shard() {
    let source = cluster();
    add_secondary(source.path());
    let reader = RoomReader::open(source.path()).unwrap();
    let client = ExportOptions {
        client_compatible: true,
        ..Default::default()
    };
    let session = Path::new("underground/save/session/FEDCBA9876543210");
    let raw = session.join("KU_ABCDEFG__");
    let encoded = source.path().join(session).join("A7H8MC6JHT1V");
    fs::rename(&encoded, source.path().join(&raw)).unwrap();

    let backup = prepare(&reader, 1, &options()).unwrap();
    assert_eq!(
        backup.entries[&raw.join("0000000002")],
        b"cave-player\0\xff"
    );
    let exported = prepare(&reader, 1, &client).unwrap();
    let caves = Path::new("Caves/save/session/FEDCBA9876543210");
    assert_eq!(
        exported.entries[&caves.join("A7H8MC6JHT1V/0000000002")],
        b"cave-player\0\xff"
    );
    let original = caves.join("KU_ABCDEFG__/0000000002");
    assert!(!exported.entries.contains_key(&original));

    fs::create_dir(&encoded).unwrap();
    fs::write(encoded.join("0000000003"), b"other snapshot").unwrap();
    for options in [options(), client] {
        let error = prepare(&reader, 1, &options).err().unwrap();
        assert!(error.to_string().contains("directories collide"), "{error}");
    }
}

#[test]
fn client_export_rejects_invalid_encoded_player_paths() {
    let source = cluster();
    add_secondary(source.path());
    let reader = RoomReader::open(source.path()).unwrap();
    let client = ExportOptions {
        client_compatible: true,
        ..Default::default()
    };
    let session = source
        .path()
        .join("underground/save/session/FEDCBA9876543210");
    fs::rename(session.join("A7H8MC6JHT1V"), session.join("A70000000000")).unwrap();
    let error = prepare(&reader, 1, &client).err().unwrap();
    assert!(error.to_string().contains("Klei ID"), "{error}");
}

#[test]
fn player_path_codec_preserves_case_and_rejects_invalid_ids() {
    for (userid, encoded) in [
        ("KU_00000000", "A7G000000000"),
        ("KU_ABCDEFGH", "A7H8MC6JHT0H"),
        ("KU_WRv6AVc8", "A7K1NP32JUC8"),
        ("KU_abcdefgh", "A7KIB6JQ56LB"),
        ("KU_ABCDEFG_", "A7H8MC6JHT1V"),
    ] {
        assert_eq!(encode_klei_id(userid).unwrap(), encoded);
        assert_eq!(native::decode_klei_id(encoded).unwrap(), userid);
    }
    for invalid in ["short", "A7K1NP32JUC!", "a7k1np32juc8", "000000000000"] {
        assert!(native::decode_klei_id(invalid).is_err());
    }
}

#[tokio::test]
async fn import_rejects_ambiguous_unsafe_and_corrupt_inputs_without_publishing() {
    let fixture = cluster();
    let entries = tree(fixture.path());
    for bad in [
        "../outside",
        "/outside",
        "C:/outside",
        "forest/save/session/X/CON.txt",
        "forest/save/session/X/../outside",
        "..\\outside",
        "\\outside",
    ] {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("result");
        let mut invalid = entries.clone();
        invalid.push((bad.into(), b"bad".to_vec()));
        let result = import_to(ImportSource::Archive(zip_archive(&invalid)), output.clone()).await;
        assert!(result.is_err(), "{bad}");
        assert!(!output.exists());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
    for additions in [
        vec![("second/cluster.ini", b"[NETWORK]".as_slice())],
        vec![
            ("forest/save/session/X/Player/a", b"a"),
            ("forest/save/session/X/player/b", b"b"),
        ],
        vec![
            ("forest/save/session/X/entry", b"a"),
            ("forest/save/session/X/entry/b", b"b"),
        ],
        vec![
            ("forest/save/session/X/same", b"a"),
            ("forest\\save\\session\\X\\same", b"b"),
        ],
    ] {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("result");
        let mut invalid = entries.clone();
        invalid.extend(
            additions
                .into_iter()
                .map(|(name, bytes)| (name.into(), bytes.to_vec())),
        );
        assert!(
            import_to(ImportSource::Archive(zip_archive(&invalid)), output.clone())
                .await
                .is_err()
        );
        assert!(!output.exists());
    }
    let root = tempfile::tempdir().unwrap();
    let output = root.path().join("result");
    let mut archive = compress_room(fixture.path(), 7, &options())
        .await
        .into_file();
    archive
        .set_len(archive.metadata().unwrap().len() - 10)
        .unwrap();
    archive.rewind().unwrap();
    assert!(
        import_to(ImportSource::Archive(archive), output.clone())
            .await
            .is_err()
    );
    assert!(!output.exists());
    fs::write(
        fixture.path().join("forest/save/shardindex"),
        "return {server = execute()}",
    )
    .unwrap();
    assert!(
        import_to(ImportSource::Path(fixture.path().into()), output.clone())
            .await
            .is_err()
    );
    assert!(!output.exists());
}

#[tokio::test]
async fn import_preserves_existing_destinations_and_refuses_links() {
    use std::os::unix::fs::symlink;
    let source = cluster();
    let root = tempfile::tempdir().unwrap();
    let output = root.path().join("existing");
    fs::create_dir(&output).unwrap();
    fs::write(output.join("keep"), b"existing").unwrap();
    let attempt = |path| import_to(ImportSource::Path(source.path().into()), path);
    assert!(attempt(output.clone()).await.is_err());
    assert_eq!(tree(&output), vec![("keep".into(), b"existing".to_vec())]);
    let link = root.path().join("link");
    symlink(&output, &link).unwrap();
    assert!(attempt(link.clone()).await.is_err());
    assert!(attempt(link.join("new")).await.is_err());
    assert!(!output.join("new").exists());
    let session = source.path().join("forest/save/session/0123456789ABCDEF");
    symlink(
        source.path().join("cluster_token.txt"),
        session.join("link"),
    )
    .unwrap();
    assert!(attempt(root.path().join("new")).await.is_err());
    assert!(!root.path().join("new").exists());
    assert!(fs::read_dir(root.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".dst-import-")
    }));
}

fn payload_archive() -> ClusterArchive {
    let mut file = memory_file().unwrap();
    file.write_all(b"archive bytes\0\xff").unwrap();
    ClusterArchive::from_file("DST-001-fixture.7z".into(), file).unwrap()
}

#[test]
fn archive_streams_share_memory_with_independent_positions() {
    let mut archive = payload_archive();
    assert!(
        fs::read_link(format!("/proc/self/fd/{}", archive.file.as_raw_fd()))
            .unwrap()
            .to_string_lossy()
            .starts_with("/memfd:dst-archive")
    );
    let mut clone = archive.try_clone().unwrap();
    let mut bytes = Vec::new();
    clone.file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"archive bytes\0\xff");
    assert_eq!(archive.file.stream_position().unwrap(), 0);
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("saved.7z");
    archive.save(&output).unwrap();
    assert_eq!(fs::read(&output).unwrap(), bytes);
    assert!(archive.save(&output).is_err());
}

#[tokio::test]
async fn export_reads_an_owned_room_without_service_calls_or_disk_artifacts() {
    let temporary = tempfile::tempdir().unwrap();
    let source = cluster();
    let root = temporary.path().join("rooms");
    let directory = root.join("001");
    fs::create_dir_all(&root).unwrap();
    fs::rename(source.path(), &directory).unwrap();
    let _owner = RoomLock::try_acquire(&directory).unwrap();
    add_secondary(&directory);
    fs::remove_file(directory.join("underground/server.ini")).unwrap();
    fs::write(directory.join(".dst-server.json"), b"private-agent-state").unwrap();
    let archive = export_room(&RoomStore::new(root), 1, options())
        .await
        .unwrap();
    assert!(!directory.join(".dst-archives").exists());
    assert_eq!(
        fs::read(directory.join(".dst-server.json")).unwrap(),
        b"private-agent-state"
    );
    let entries = contents(archive);
    assert_eq!(
        entries["001/forest/save/session/0123456789ABCDEF/0000000001"],
        FOREST
    );
    assert!(
        entries
            .keys()
            .all(|path| !path.starts_with("001/underground/"))
    );
    assert!(directory.join("underground/save/shardindex").is_file());
}

use tokio::{io::AsyncWriteExt, sync::oneshot};

const FOREST: &[u8] = crate::test_support::SAVED_FOREST.as_bytes();
const CAVE: &[u8] = br#"return {
    meta={session_identifier="FEDCBA9876543210"},ents={},
    map={prefab="cave",width=1,height=1,tiles="VlJTTgABAAAAAgA=",persistdata={},
        topology={ids={},nodes={},edges={},colours={},level_type="SURVIVAL"}}
}"#;

fn write_activity(root: &Path, contents: &[u8]) {
    for name in [
        crate::files::ACTIVITY_FILE,
        ".dst.turso-wal",
        ".dst.turso-tshm",
    ] {
        fs::write(root.join(name), contents).unwrap();
    }
}

fn cluster() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (name, bytes) in [
            ("cluster.ini", b"[NETWORK]\ncluster_name = Shared\ncluster_password = private-password\n[SHARD]\ncluster_key = private-key\n[STEAM]\nsteam_group_id = 123\nsteam_group_only = true\n".as_slice()),
            ("cluster_token.txt", b"private-token"),
            ("adminlist.txt", b"private-admin"),
            ("mods/modsettings.lua", b"ForceEnableMod(\"workshop-123\")\n"),
            ("mods/dedicated_server_mods_setup.lua", b"ServerModSetup(\"123\")\n"),
            ("forest/server.ini", b"[SHARD]\nis_master = true\ncluster_key = private-key\n[ACCOUNT]\nencode_user_path = false\n"),
            ("forest/worldgenoverride.lua", b"return {override_enabled=true,preset=\"SURVIVAL_TOGETHER\"}"),
            ("forest/modoverrides.lua", b"return {client_mods_disabled=true,[\"workshop-123\"]={enabled=true,configuration_options={difficulty=\"hard\"}}}"),
            ("forest/save/shardindex", b"KLEI     1 return {session_id=\"0123456789ABCDEF\",world={password=\"world-progress\"},server={password=\"private-index-password\",cluster_key=\"private-key\",clan={id=\"123\"},privacy_type=3,encode_user_path=false},enabled_mods={client_mods_disabled=true,[\"workshop-123\"]={enabled=true,configuration_options={difficulty=\"hard\"}}}}"),
            ("forest/save/session/0123456789ABCDEF/0000000001", FOREST),
            ("forest/save/session/0123456789ABCDEF/0000000001.meta", b"world-meta\0\xff"),
            ("forest/save/session/0123456789ABCDEF/KU_ABCDEFG__/0000000001", b"player\0\xff"),
            ("forest/save/session/0123456789ABCDEF/KU_ABCDEFG__/0000000001.meta", b"player-meta\0\xff"),
            ("forest/save/session/0123456789ABCDEF/KU_ABCDEFG__/savelocation", b"\x81\0\0\0\x01\0\0\0\x02"),
            ("forest/save/session/0123456789ABCDEF/KU_ABCDEFG__/.dst-server.json", b"private-control"),
            ("forest/save/session/0123456789ABCDEF/.dst-maintenance/private", b"private-ignored"),
            ("forest/save/session/0123456789ABCDEF/.world_metadata", b"hidden-world-progress"),
            ("forest/save/recipebook", b"recipe-progress\0\xff"),
            ("forest/save/reforged_achievements_server", b"achievement-progress\0\xff"),
            ("forest/save/reforged_exp_server", b"experience-progress\0\xff"),
            ("forest/save/mod_config_data/mod_worldjump_data_1", b"worldjump-progress\0\xff"),
            ("forest/save/mod_config_data/cache", b"private-cache"),
            ("forest/save/server_temp/data", b"private-temporary"),
            ("forest/save/client_temp/data", b"private-client-cache"),
            ("forest/save/shardindex_time", b"private-timestamp"),
            ("forest/save/modindex", b"private-mod-cache"),
            ("forest/save/boot_modindex", b"private-mod-cache"),
            ("forest/save/profile", b"private-profile"),
            ("forest/save/cached_userid", b"private-user-cache"),
            ("forest/save/event_match_stats/event", b"private-event-stats"),
            ("forest/save/world_presets/preset", b"private-preset-cache"),
            ("forest/backup/world", b"private-backup"),
            ("forest/server_log.txt", b"private-log"),
            ("forest/server_chat_log.txt", b"private-chat-log"),
            ("mods/ugc/content/322330/mod/modmain.lua", b"private-downloaded-mod"),
        ] {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
    root
}

fn add_secondary(root: &Path) {
    let cluster_ini = root.join("cluster.ini");
    fs::write(
        &cluster_ini,
        fs::read_to_string(&cluster_ini).unwrap().replace(
            "[SHARD]\n",
            "[SHARD]\nshard_enabled = true\nmaster_ip = 127.0.0.1\n",
        ),
    )
    .unwrap();
    for (name, bytes) in [
            ("underground/server.ini", b"[SHARD]\nis_master = false\nname = Below\nid = 2\ncluster_key = private-key\n[NETWORK]\nserver_port = 11000\n[STEAM]\nmaster_server_port = 27017\n[ACCOUNT]\nencode_user_path = true\n".as_slice()),
            ("underground/worldgenoverride.lua", b"return {override_enabled=true,preset=\"DST_CAVE\"}"),
            ("underground/save/shardindex", b"KLEI     1 return {session_id=\"FEDCBA9876543210\",version=5,world={options={location=\"cave\"}},server={encode_user_path=true},enabled_mods={}}"),
            ("underground/save/session/FEDCBA9876543210/0000000002", CAVE),
            ("underground/save/session/FEDCBA9876543210/A7H8MC6JHT1V/0000000002", b"cave-player\0\xff"),
            ("underground/save/session/FEDCBA9876543210/A7H8MC6JHT1V/savelocation", b"\x81\0\0\0\x02\0\0\0\x02"),
        ] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
}

fn options() -> ExportOptions {
    ExportOptions {
        archive_root: Some("001".into()),
        ..Default::default()
    }
}

fn contents(archive: ClusterArchive) -> BTreeMap<String, Vec<u8>> {
    let mut reader =
        sevenz_turbo::ArchiveReader::new(archive.file, sevenz_turbo::Password::empty()).unwrap();
    assert!(reader.archive().blocks.iter().all(|block| {
        block.coders.iter().any(|coder| {
            coder.encoder_method_id() == sevenz_turbo::EncoderMethod::ID_LZMA2
                // The encoder can shrink the 64 MiB dictionary for small files.
                && matches!(coder.properties(), [0..=28])
        })
    }));
    let mut files = BTreeMap::new();
    reader
        .for_each_entries(|entry, bytes| {
            let mut content = Vec::new();
            bytes.read_to_end(&mut content).unwrap();
            assert!(files.insert(entry.name.clone(), content).is_none());
            Ok(true)
        })
        .unwrap();
    files
}

#[tokio::test]
async fn round_trip_preserves_native_progress_and_removes_targeted_credentials() {
    for (client, source_encoded) in [(false, false), (true, false), (false, true), (true, true)] {
        let root = cluster();
        write_activity(root.path(), b"private-statistics");
        write_activity(
            &root.path().join("forest/save/session/0123456789ABCDEF"),
            b"private-statistics",
        );
        if client {
            add_secondary(root.path());
        }
        let ini = root.path().join("cluster.ini");
        fs::write(
            &ini,
            fs::read_to_string(&ini)
                .unwrap()
                .replace("[NETWORK]", "[NETWORK]\nwhitelist_slots = 20"),
        )
        .unwrap();
        // The index supplies false by default. An explicit server.ini must win.
        let server = root.path().join("forest/server.ini");
        let encoding = if source_encoded {
            "encode_user_path = true"
        } else {
            ""
        };
        fs::write(
            &server,
            fs::read_to_string(&server)
                .unwrap()
                .replace("encode_user_path = false", encoding),
        )
        .unwrap();
        if source_encoded {
            let session = root.path().join("forest/save/session/0123456789ABCDEF");
            fs::rename(
                session.join("KU_ABCDEFG__"),
                session.join(encode_klei_id("KU_ABCDEFG_").unwrap()),
            )
            .unwrap();
        }
        let index_path = root.path().join("forest/save/shardindex");
        fs::write(
            &index_path,
            fs::read_to_string(&index_path)
                .unwrap()
                .replace("server={", "server={max_players=32,"),
        )
        .unwrap();
        let before = fs::read(&index_path).unwrap();
        let lock = RoomLock::try_acquire(root.path()).unwrap();
        let options = if client {
            ExportOptions {
                client_compatible: true,
                ..Default::default()
            }
        } else {
            options()
        };
        let source_before = tree(root.path());
        let prepared = prepare(&lock, 1, &options).unwrap();
        let configuration = ClusterConfig::from_files(&prepared.entries)
            .unwrap()
            .resolved();
        let key = configuration["settings"]["cluster_key"].as_str().unwrap();
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(
            configuration["shards"]
                .as_object()
                .unwrap()
                .values()
                .all(|shard| shard["settings"]["cluster_key"].is_null())
        );
        let repeated = prepare(&lock, 1, &options).unwrap();
        let repeated = ClusterConfig::from_files(&repeated.entries)
            .unwrap()
            .resolved();
        assert_ne!(
            configuration["settings"]["cluster_key"],
            repeated["settings"]["cluster_key"]
        );
        assert_eq!(tree(root.path()), source_before);
        // Compression uses the bytes already captured, even if the game saves again.
        fs::write(
            root.path()
                .join("forest/save/session/0123456789ABCDEF/0000000001"),
            b"new world",
        )
        .unwrap();
        let files = contents(prepared.compress().await.unwrap());
        assert_eq!(fs::read(index_path).unwrap(), before);
        assert_eq!(files.len(), if client { 24 } else { 17 });
        assert!(
            files
                .values()
                .all(|bytes| !String::from_utf8_lossy(bytes).contains("private-"))
        );
        let (directory, shard) = if client {
            ("Cluster_1", "Master")
        } else {
            ("001", "forest")
        };
        let prefix = format!("{directory}/{shard}");
        let base = format!("{prefix}/save/session/0123456789ABCDEF");
        assert_eq!(&files[&format!("{base}/0000000001")], FOREST);
        let player = if client || source_encoded {
            encode_klei_id("KU_ABCDEFG_").unwrap()
        } else {
            "KU_ABCDEFG__".into()
        };
        assert_eq!(
            &files[&format!("{base}/{player}/0000000001")],
            b"player\0\xff"
        );
        assert_eq!(
            &files[&format!("{base}/{player}/savelocation")],
            b"\x81\0\0\0\x01\0\0\0\x02"
        );
        assert_eq!(
            &files[&format!("{base}/{player}/0000000001.meta")],
            b"player-meta\0\xff"
        );
        assert_eq!(
            &files[&format!("{prefix}/save/mod_config_data/mod_worldjump_data_1")],
            b"worldjump-progress\0\xff"
        );
        assert_eq!(
            &files[&format!("{prefix}/save/reforged_exp_server")],
            b"experience-progress\0\xff"
        );
        let index = lua::parse_return_table(
            std::str::from_utf8(&files[&format!("{prefix}/save/shardindex")]).unwrap(),
        )
        .unwrap();
        let expected_server = if client {
            serde_json::json!({"name":"Shared","description":"","privacy_type":0,"encode_user_path":true,"max_players":32})
        } else {
            serde_json::json!({"privacy_type":0,"encode_user_path":source_encoded,"max_players":32})
        };
        assert_eq!(index["server"], expected_server);
        assert_eq!(index["world"]["password"], "world-progress");
        assert_eq!(index["enabled_mods"]["workshop-123"]["enabled"], true);
        assert_eq!(
            index["enabled_mods"]["workshop-123"]["configuration_options"]["difficulty"],
            "hard"
        );
        let mut mods = lua::parse_return_table(
            std::str::from_utf8(&files[&format!("{prefix}/modoverrides.lua")]).unwrap(),
        )
        .unwrap();
        assert_eq!(mods["client_mods_disabled"], true);
        if client {
            mods.as_object_mut().unwrap().remove("client_mods_disabled");
        }
        assert_eq!(mods, index["enabled_mods"]);
        let ini = String::from_utf8_lossy(&files[&format!("{directory}/cluster.ini")]);
        assert!(!ini.contains("steam_group"));
        assert!(ini.contains(&format!("cluster_key = {key}")));
        assert!(ini.contains("whitelist_slots = 20") && ini.contains("max_players = 32"));
        let ini = String::from_utf8_lossy(&files[&format!("{prefix}/server.ini")]);
        assert!(ini.contains(&format!("encode_user_path = {}", client || source_encoded)));
        if client {
            assert!(files.keys().all(|path| path.starts_with("Cluster_1/")));
            assert!(
                !files
                    .keys()
                    .any(|path| path.contains("/forest/") || path.contains("/underground/"))
            );
            let cave = "Cluster_1/Caves/save/session/FEDCBA9876543210";
            assert_eq!(&files[&format!("{cave}/0000000002")], CAVE);
            assert_eq!(
                &files[&format!("{cave}/A7H8MC6JHT1V/0000000002")],
                b"cave-player\0\xff"
            );
            assert_eq!(
                &files[&format!("{cave}/A7H8MC6JHT1V/savelocation")],
                b"\x81\0\0\0\x02\0\0\0\x02"
            );
            assert!(files.contains_key("Cluster_1/Caves/worldgenoverride.lua"));
        }
    }
    assert_eq!(encode_klei_id("KU_ABCDEFG_").unwrap(), "A7H8MC6JHT1V");
}

#[tokio::test]
async fn replacing_worlds_requires_a_readable_head_in_the_indexed_session() -> Result<()> {
    let source = cluster();
    add_secondary(source.path());
    let target = cluster();
    add_secondary(target.path());
    drop(RoomLock::try_acquire(target.path())?);
    let room = RoomReader::open(source.path())?;
    let slot = ExportOptions {
        client_compatible: true,
        ..Default::default()
    };
    let latest = "forest/save/session/0123456789ABCDEF/0000000002";
    for bad in [
        &FOREST[..FOREST.len() / 2],
        CAVE,
        b"opaque",
        b"local savedata = {}",
    ] {
        fs::write(source.path().join(latest), bad)?;
        assert!(prepare(&room, 7, &slot).is_err());
        for input in [
            ImportSource::Path(source.path().into()),
            ImportSource::Archive(zip_archive(&tree(source.path()))),
        ] {
            let imported = import_cluster(input).await?;
            assert_apply_rejected(&imported, target.path(), ImportLevel::Data, "0000000002");
        }
    }
    let wrapped = crate::saves::encode_klei(FOREST, crate::saves::KleiEncoding::Klei1D)?;
    fs::write(source.path().join(latest), &wrapped)?;
    prepare(&room, 7, &slot)?;
    import_directory(source.path())
        .await
        .apply(target.path(), ImportLevel::Data)?;
    assert_eq!(fs::read(target.path().join(latest))?, wrapped);
    fs::remove_dir_all(source.path().join("forest/save"))?;
    assert!(prepare(&room, 7, &slot).is_err());
    prepare(&room, 7, &options())?;
    Ok(())
}

#[test]
fn client_export_fills_missing_master_slot_strings() -> Result<()> {
    let root = cluster();
    add_secondary(root.path());
    let room = RoomReader::open(root.path())?;
    let index = root.path().join("forest/save/shardindex");
    let mut config = ClusterConfig::load(&room)?.to_value();
    config["settings"]["cluster_name"] = serde_json::Value::Null;
    config["settings"]["cluster_description"] = "Lobby".into();
    let options = ExportOptions {
        client_compatible: true,
        configuration: Some(ClusterConfig::from_value(config)?.into()),
        ..Default::default()
    };
    for (fields, name, description) in [
        ("encode_user_path=false", "Cluster_7", "Lobby"),
        ("name='Saved'", "Saved", "Lobby"),
        ("description='Original'", "Cluster_7", "Original"),
        ("name='',description=''", "", ""),
        ("name=false,description={}", "Cluster_7", "Lobby"),
    ] {
        fs::write(
            &index,
            format!(
                "KLEI     1 return {{version=5,session_id='0123456789ABCDEF',server={{{fields}}}}}"
            ),
        )?;
        let archive = prepare(&room, 7, &options)?;
        let read = |path: &str| {
            lua::parse_return_table(std::str::from_utf8(&archive.entries[Path::new(path)])?)
        };
        let master = read("Master/save/shardindex")?;
        assert!(master["world"].is_object());
        assert_eq!(master["enabled_mods"]["workshop-123"]["enabled"], true);
        assert_eq!(
            master["server"],
            serde_json::json!({"name":name,"description":description,"encode_user_path":true})
        );
        assert_eq!(
            read("Caves/save/shardindex")?["server"],
            serde_json::json!({"encode_user_path":true})
        );
    }
    Ok(())
}

#[tokio::test]
async fn customized_configuration_preserves_topology_and_native_source_encoding() {
    let root = cluster();
    add_secondary(root.path());
    let lock = RoomLock::try_acquire(root.path()).unwrap();
    let mut value = ClusterConfig::load(&lock).unwrap().to_value();
    value["settings"]["cluster_name"] = "Customized archive".into();
    value["shards"]["forest"]["settings"]["encode_user_path"] = true.into();
    let mut options = ExportOptions {
        configuration: Some(ClusterConfig::from_value(value.clone()).unwrap().into()),
        ..options()
    };
    let error = prepare(&lock, 1, &options).err().unwrap();
    assert!(
        error
            .to_string()
            .contains("preserve source player path encoding")
    );
    options.client_compatible = true;
    options.archive_root = None;
    value["shards"]["underground"]["settings"]["id"] = 4.into();
    options.configuration = Some(ClusterConfig::from_value(value.clone()).unwrap().into());
    assert!(
        prepare(&lock, 1, &options)
            .err()
            .unwrap()
            .to_string()
            .contains("source shard ID")
    );
    value["shards"]["underground"]["settings"]["id"] = 2.into();
    options.configuration = Some(ClusterConfig::from_value(value.clone()).unwrap().into());
    let files = contents(
        prepare(&lock, 1, &options)
            .unwrap()
            .compress()
            .await
            .unwrap(),
    );
    assert!(
        String::from_utf8_lossy(&files["Cluster_1/cluster.ini"]).contains("Customized archive")
    );
    assert!(
        files.contains_key(
            "Cluster_1/Master/save/session/0123456789ABCDEF/A7H8MC6JHT1V/savelocation"
        )
    );
    assert!(
        !String::from_utf8_lossy(&fs::read(root.path().join("cluster.ini")).unwrap())
            .contains("Customized archive")
    );
    let shard = value["shards"]
        .as_object_mut()
        .unwrap()
        .remove("forest")
        .unwrap();
    value["shards"]["different-world"] = shard;
    options.configuration = Some(ClusterConfig::from_value(value).unwrap().into());
    let error = prepare(&lock, 1, &options).err().unwrap();
    assert!(error.to_string().contains("source shard topology"));

    fs::remove_file(root.path().join("mods/modsettings.lua")).unwrap();
    fs::remove_file(root.path().join("mods/dedicated_server_mods_setup.lua")).unwrap();
    let prepared = prepare(
        &lock,
        1,
        &ExportOptions {
            archive_root: Some("001".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        prepared
            .entries
            .contains_key(Path::new("mods/modsettings.lua"))
    );
    assert!(
        prepared
            .entries
            .contains_key(Path::new("mods/dedicated_server_mods_setup.lua"))
    );
}

#[test]
fn rejects_symlinks_special_files_collisions_unsafe_paths_and_incomplete_indexes() {
    use std::os::unix::fs::symlink;
    for violation in [
        "symlink",
        "directory_symlink",
        "fifo",
        "windows",
        "case",
        "legacy",
        "legacy_session",
        "index",
    ] {
        let root = cluster();
        let session = root.path().join("forest/save/session/0123456789ABCDEF");
        match violation {
            "symlink" => {
                symlink(root.path().join("cluster_token.txt"), session.join("leak")).unwrap()
            }
            "directory_symlink" => {
                fs::rename(&session, root.path().join("moved")).unwrap();
                symlink(root.path().join("moved"), &session).unwrap();
            }
            "fifo" => {
                use std::os::unix::ffi::OsStrExt;
                let path =
                    std::ffi::CString::new(session.join("pipe").as_os_str().as_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            }
            "windows" => fs::write(session.join("COM1.txt"), b"unsafe").unwrap(),
            "case" => {
                fs::write(session.join("Other"), b"first").unwrap();
                fs::write(session.join("other"), b"second").unwrap();
            }
            "legacy" => {
                fs::remove_file(root.path().join("forest/save/shardindex")).unwrap();
                fs::write(root.path().join("forest/save/saveindex"), b"legacy").unwrap();
            }
            "legacy_session" => fs::write(
                root.path().join("forest/save/shardindex"),
                b"return {session_id='0123456789ABCDEF',server={use_legacy_session_path=true}}",
            )
            .unwrap(),
            "index" => fs::write(
                root.path().join("forest/save/shardindex"),
                b"return {server=execute()}",
            )
            .unwrap(),
            _ => unreachable!(),
        }
        let lock = RoomLock::try_acquire(root.path()).unwrap();
        assert!(prepare(&lock, 1, &options()).is_err(), "{violation}");
    }
}

#[test]
fn client_exports_require_two_shards_and_reject_ambiguous_destinations() {
    let root = cluster();
    let reader = RoomReader::open(root.path()).unwrap();
    let mut options = ExportOptions {
        client_compatible: true,
        ..Default::default()
    };
    assert!(
        prepare(&reader, 7, &options)
            .err()
            .unwrap()
            .to_string()
            .contains("exactly two shards")
    );
    add_secondary(root.path());
    options.archive_root = Some("custom".into());
    assert!(
        prepare(&reader, 7, &options)
            .err()
            .unwrap()
            .to_string()
            .contains("archive_root cannot be overridden")
    );
    options.archive_root = None;
    fs::remove_file(root.path().join("cluster_token.txt")).unwrap();
    assert_eq!(
        prepare(&reader, 7, &options).unwrap().archive_root,
        "Cluster_7"
    );

    let collision = root
        .path()
        .join("forest/save/session/0123456789ABCDEF/A7H8MC6JHT1V");
    fs::create_dir(&collision).unwrap();
    fs::write(collision.join("different-snapshot"), b"second player").unwrap();
    assert!(
        prepare(&reader, 7, &options)
            .err()
            .unwrap()
            .to_string()
            .contains("player save directories collide")
    );
    fs::remove_dir_all(collision).unwrap();

    fs::create_dir(root.path().join("third")).unwrap();
    fs::write(root.path().join("third/server.ini"), "[SHARD]\nis_master = false\nname = Third\nid = 3\ncluster_key = private-key\n[NETWORK]\nserver_port = 11001\n[STEAM]\nmaster_server_port = 27018\n").unwrap();
    assert!(
        prepare(&reader, 7, &options)
            .err()
            .unwrap()
            .to_string()
            .contains("exactly two shards")
    );
    options.client_compatible = false;
    options.archive_root = Some("007".into());
    assert!(prepare(&reader, 7, &options).is_ok());
}

#[tokio::test]
async fn stopped_export_waits_for_compression_before_locking_the_room() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut host = crate::host::Host::new(root.path(), root.path());
    host.systemd.executable = root.path().join("unused-systemctl");
    let directory = host.rooms.path(1)?;
    fs::create_dir(&directory)?;
    fs::write(host.quadlet_dir.join("dst-001.container"), "")?;

    let options = crate::host::ExportOptions {
        require_stopped: true,
        ..Default::default()
    };
    let permit = COMPRESSION.acquire().await?;
    for compression_level in [0, 10] {
        let invalid = std::pin::pin!(host.export(
            1,
            crate::host::ExportOptions {
                compression_level,
                ..options
            }
        ));
        assert!(matches!(
            futures::poll!(invalid),
            std::task::Poll::Ready(Err(_))
        ));
    }
    let mut export = std::pin::pin!(host.export(1, options));
    assert!(futures::poll!(&mut export).is_pending());
    let _owner = RoomLock::try_acquire(directory)?;
    drop(permit);
    let error = export.await.err().unwrap().downcast::<std::io::Error>()?;
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    Ok(())
}

#[tokio::test]
async fn cancelled_compression_retains_global_permit_until_worker_finishes() {
    let (started, start) = oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let task = tokio::spawn(compression_worker(move || {
        started.send(()).unwrap();
        released.recv().unwrap();
        Ok(())
    }));
    start.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(COMPRESSION.try_acquire().is_err());
    release.send(()).unwrap();
    let _permit = tokio::time::timeout(Duration::from_secs(3), COMPRESSION.acquire())
        .await
        .unwrap()
        .unwrap();
}

#[derive(Clone, Copy, Debug)]
enum Scenario {
    Success,
    PartFailure,
    Cancel,
    Drop,
    AbortFailure,
}

async fn run_multipart_scenario(scenario: Scenario) -> (Vec<String>, Option<Result<UploadResult>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (part_started, part_seen) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let two_parts = matches!(scenario, Scenario::Success);
    let request_count = if two_parts { 4 } else { 3 };
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        let mut part_started = Some(part_started);
        let mut released = Some(released);
        for _ in 0..request_count {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = crate::test_support::read_http_request(&mut stream)
                .await
                .unwrap();
            let first = request.headers.lines().next().unwrap();
            let (status, body) = if first.starts_with("POST ") && first.contains("uploads") {
                assert!(
                    request
                        .headers
                        .to_lowercase()
                        .contains("content-type: application/x-7z-compressed")
                );
                (
                    200,
                    "<InitiateMultipartUploadResult><Bucket>test</Bucket><Key>room.7z</Key><UploadId>upload-1</UploadId></InitiateMultipartUploadResult>",
                )
            } else if first.starts_with("PUT ") && two_parts && requests.len() == 1 {
                assert_eq!(request.body.len(), PART_BYTES);
                assert!(request.body.iter().all(|&byte| byte == 0));
                (200, "")
            } else if first.starts_with("PUT ") {
                assert_eq!(request.body, b"archive payload");
                part_started.take().unwrap().send(()).unwrap();
                if matches!(scenario, Scenario::Cancel | Scenario::Drop) {
                    released.take().unwrap().await.unwrap();
                }
                if matches!(scenario, Scenario::PartFailure | Scenario::AbortFailure) {
                    (
                        403,
                        "<Error><Code>AccessDenied</Code><Message>test denial</Message></Error>",
                    )
                } else {
                    (200, "")
                }
            } else if first.starts_with("DELETE ") {
                if matches!(scenario, Scenario::AbortFailure) {
                    (
                        403,
                        "<Error><Code>AccessDenied</Code><Message>cannot abort</Message></Error>",
                    )
                } else {
                    (204, "")
                }
            } else {
                assert!(matches!(scenario, Scenario::Success));
                (
                    200,
                    "<CompleteMultipartUploadResult><Bucket>test</Bucket><Key>room.7z</Key><ETag>etag</ETag></CompleteMultipartUploadResult>",
                )
            };
            requests.push(request.headers);
            let reply =
                crate::test_support::http_response(status, "ETag: \"etag\"\r\n", body.as_bytes());
            stream.write_all(&reply).await.unwrap();
            stream.shutdown().await.unwrap();
        }
        requests
    });
    let store = AmazonS3Builder::new()
        .with_bucket_name("test")
        .with_endpoint(endpoint)
        .with_region("auto")
        .with_access_key_id("test-key")
        .with_secret_access_key("test-secret")
        .with_token("test-token")
        .with_allow_http(true)
        .with_retry(object_store::RetryConfig {
            max_retries: 0,
            ..Default::default()
        })
        .build()
        .unwrap();
    let mut file = memory_file().unwrap();
    if two_parts {
        file.seek(std::io::SeekFrom::Start(PART_BYTES as u64))
            .unwrap();
    }
    file.write_all(b"archive payload").unwrap();
    let archive = ClusterArchive {
        filename: "room.7z".into(),
        file,
    };
    let task = archive
        .start_upload(Arc::new(store), "prefix/pre-", Some("https://public/"))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), part_seen)
        .await
        .unwrap()
        .unwrap();
    let outcome = match scenario {
        Scenario::Drop => {
            drop(task);
            release.send(()).unwrap();
            None
        }
        Scenario::Cancel => {
            {
                let mut waiting = std::pin::pin!(task.clone().wait());
                assert!(futures::poll!(&mut waiting).is_pending());
            }
            let mut cancel =
                std::pin::pin!(task.clone().wait_until_cancelled(std::future::ready(())));
            assert!(futures::poll!(&mut cancel).is_pending());
            release.send(()).unwrap();
            let outcome = cancel.await;
            task.request_cancel();
            assert!(task.finish().await.unwrap().is_none());
            Some(outcome)
        }
        Scenario::Success => {
            let (first, second) = tokio::join!(task.clone().wait(), task.clone().wait());
            task.request_cancel();
            let completed = task.finish().await.unwrap().unwrap();
            assert_eq!(second.unwrap().key, completed.key);
            Some(first)
        }
        _ => Some(task.wait().await),
    };
    let requests = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(requests.len(), request_count);
    assert!(requests[0].contains("/test/prefix/pre-room.7z?uploads"));
    assert!(
        requests[0]
            .to_lowercase()
            .contains("x-amz-security-token: test-token")
    );
    (requests, outcome)
}

#[tokio::test]
async fn multipart_upload_sets_attributes_and_returns_public_url() {
    let (requests, outcome) = run_multipart_scenario(Scenario::Success).await;
    let result = outcome.unwrap().unwrap();
    assert_eq!(result.key, "prefix/pre-room.7z");
    assert_eq!(result.url.as_deref(), Some("https://public/pre-room.7z"));
    assert!(requests[3].starts_with("POST "));
}

#[tokio::test]
async fn multipart_upload_aborts_after_part_failure() {
    let (requests, outcome) = run_multipart_scenario(Scenario::PartFailure).await;
    assert!(format!("{:#}", outcome.unwrap().unwrap_err()).contains("upload archive part"));
    assert!(requests[2].starts_with("DELETE "));
}

#[tokio::test]
async fn multipart_upload_aborts_when_cancelled() {
    let (requests, outcome) = run_multipart_scenario(Scenario::Cancel).await;
    assert_eq!(
        outcome.unwrap().unwrap_err().to_string(),
        "archive upload cancelled"
    );
    assert!(requests[2].starts_with("DELETE "));
}

#[tokio::test]
async fn multipart_upload_aborts_when_dropped() {
    let (requests, outcome) = run_multipart_scenario(Scenario::Drop).await;
    assert!(outcome.is_none());
    assert!(requests[2].starts_with("DELETE "));
}

#[tokio::test]
async fn multipart_upload_reports_abort_failure() {
    let (requests, outcome) = run_multipart_scenario(Scenario::AbortFailure).await;
    assert!(format!("{:#}", outcome.unwrap().unwrap_err()).contains("multipart abort failed"));
    assert!(requests[2].starts_with("DELETE "));
}

#[tokio::test]
async fn import_uses_saved_options_until_both_world_presets_replace_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let shard = root.path().join("Master");
    let index = Path::new("Master/save/shardindex");
    fs::create_dir_all(shard.join("save"))?;
    fs::write(
        root.path().join(index),
        "return {version=4,server={game_mode='wilderness'},world={options={id='SAVED',name='world',desc='',location='forest',overrides={task_set='default',day='onlynight'}}}}",
    )?;
    for (world, replaced) in [
        ("override_enabled=false,preset='SURVIVAL_TOGETHER'", false),
        ("preset='SURVIVAL_TOGETHER'", false),
        ("override_enabled=true,overrides={day='onlyday'}", false),
        ("override_enabled=true,worldgen_preset='ENDLESS'", false),
        ("override_enabled=true,settings_preset='ENDLESS'", false),
        ("override_enabled=true,preset='MOD_UNKNOWN'", false),
        ("override_enabled=true,preset='SURVIVAL_TOGETHER'", true),
    ] {
        fs::write(
            shard.join("worldgenoverride.lua"),
            format!("return {{{world}}}"),
        )?;
        let imported = import_directory(root.path()).await;
        let config = imported.configuration().to_value();
        assert_eq!(config["settings"]["game_mode"], "survival", "{world}");
        let master = &config["shards"]["Master"];
        assert!(master["world"].is_object());
        assert_eq!(master["level"].is_null(), replaced, "{world}");
        if !replaced {
            assert_eq!(master["level"]["overrides"]["values"]["day"], "onlynight");
        }
    }
    fs::write(
        shard.join("leveldataoverride.lua"),
        "return {id='EXPLICIT',name='world',desc='',location='forest',overrides={task_set='default'}}",
    )?;
    let imported = import_directory(root.path()).await;
    let config = imported.configuration().to_value();
    assert_eq!(config["shards"]["Master"]["level"]["id"], "EXPLICIT");
    assert_eq!(config["settings"]["game_mode"], "survival");
    let saved = lua::parse_return_table(std::str::from_utf8(&imported.files()[index])?)?;
    assert_eq!(saved["server"]["game_mode"], "wilderness");
    assert_eq!(saved["world"]["options"]["id"], "SAVED");
    Ok(())
}

#[tokio::test]
async fn import_keeps_the_matching_event_level_with_both_presets_enabled() -> Result<()> {
    let root = tempfile::tempdir()?;
    let shard = root.path().join("Master");
    fs::create_dir_all(shard.join("save"))?;
    fs::write(
        shard.join("save/shardindex"),
        "return {version=4,server={game_mode='quagmire'},world={options={id='QUAGMIRE',name='Feast',desc='',location='quagmire',overrides={task_set='quagmire_taskset'}}}}",
    )?;
    fs::write(
        shard.join("worldgenoverride.lua"),
        "return {override_enabled=true,preset='QUAGMIRE'}",
    )?;
    let imported = import_directory(root.path()).await;
    let config = imported.configuration().to_value();
    assert_eq!(config["settings"]["game_mode"], "quagmire");
    assert_eq!(config["shards"]["Master"]["level"]["name"], "Feast");
    Ok(())
}

#[tokio::test]
async fn import_uses_custom_preset_bases_instead_of_stale_indexed_levels() -> Result<()> {
    let root = tempfile::tempdir()?;
    let shards = [
        ("Top", "cave", "SURVIVAL_TOGETHER"),
        ("Bottom", "forest", "DST_CAVE"),
    ];
    for (name, location, baseid) in shards {
        let shard = root.path().join(name);
        let presets = shard.join("save/world_presets");
        fs::create_dir_all(&presets)?;
        fs::write(
            shard.join("save/shardindex"),
            crate::files::render_lua_table(&serde_json::json!({
                "server": {"name": name},
                "world": {"options": {"id": "SAVED", "name": "", "desc": "", "location": location, "overrides": {}}},
            }))?,
        )?;
        fs::write(
            shard.join("worldgenoverride.lua"),
            "return {override_enabled=true,preset='CUSTOM_A'}",
        )?;
        for ext in ["wsp", "wgp"] {
            fs::write(
                presets.join(format!("CUSTOM_A.{ext}")),
                format!("return {{baseid='{baseid}',name='A',desc='',overrides={{}}}}"),
            )?;
        }
    }
    let config = crate::config::ClusterConfig::from_dir(root.path())?;
    assert!(config.shards["Top"].settings.is_master());
    assert!(!config.shards["Bottom"].settings.is_master());
    for input in [
        ImportSource::Path(root.path().into()),
        ImportSource::Archive(zip_archive(&tree(root.path()))),
    ] {
        let imported = import_cluster(input).await?;
        let config = imported.configuration().to_value();
        assert_eq!(config["settings"]["cluster_name"], "Top");
        assert_eq!(config["shards"]["Top"]["settings"]["is_master"], true);
        for (name, location, _) in shards {
            assert!(config["shards"][name]["level"].is_null());
            let index = Path::new(name).join("save/shardindex");
            let saved = lua::parse_return_table(std::str::from_utf8(&imported.files()[&index])?)?;
            assert_eq!(saved["world"]["options"]["location"], location);
        }
    }
    Ok(())
}

#[tokio::test]
async fn import_ignores_disabled_presets_when_inferring_the_master() -> Result<()> {
    let root = tempfile::tempdir()?;
    for (shard, location, task_set, preset) in [
        ("Above", "forest", "default", "DST_CAVE"),
        ("Below", "cave", "cave_default", "SURVIVAL_TOGETHER"),
    ] {
        let base = root.path().join(shard);
        fs::create_dir_all(base.join("save"))?;
        fs::write(
            base.join("save/shardindex"),
            crate::files::render_lua_table(&serde_json::json!({
                "server": {"name": shard},
                "world": {"options": {"id": "SAVED", "name": "", "desc": "", "location": location,
                    "overrides": {"task_set": task_set}}},
            }))?,
        )?;
        fs::write(
            base.join("worldgenoverride.lua"),
            format!("return {{override_enabled=false,preset='{preset}'}}"),
        )?;
    }
    let imported = import_directory(root.path()).await;
    assert_eq!(
        imported.configuration().to_value()["settings"]["cluster_name"],
        "Above"
    );
    fs::write(
        root.path().join("Below/worldgenoverride.lua"),
        "return {override_enabled=true,preset='SURVIVAL_TOGETHER'}",
    )?;
    let imported = import_directory(root.path()).await;
    assert_eq!(
        imported.configuration().to_value()["settings"]["cluster_name"],
        "Below"
    );
    Ok(())
}

#[tokio::test]
async fn transfers_fill_missing_world_tables_without_changing_backups() -> Result<()> {
    let root = cluster();
    add_secondary(root.path());
    let room = RoomReader::open(root.path())?;
    let path = Path::new("underground/save/shardindex");
    let client = ExportOptions {
        client_compatible: true,
        ..Default::default()
    };
    let read = |bytes: &[u8]| lua::parse_return_table(std::str::from_utf8(bytes)?);
    fs::write(
        root.path().join(path),
        "return {session_id='FEDCBA9876543210',server={}}",
    )?;
    let backup = prepare(&room, 1, &options())?;
    assert!(read(&backup.entries[path])?.get("world").is_none());
    let exported = prepare(&room, 1, &client)?;
    let imported = import_directory(root.path()).await;
    for bytes in [
        &exported.entries[Path::new("Caves/save/shardindex")],
        &imported.files()[path],
    ] {
        assert_eq!(read(bytes)?["world"], serde_json::json!({}));
    }
    fs::write(
        root.path().join(path),
        "return {session_id='FEDCBA9876543210',server={},world=false}",
    )?;
    assert!(prepare(&room, 1, &client).is_err());
    assert!(
        import_cluster(ImportSource::Path(root.path().into()))
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn client_slot_keeps_empty_mod_lists_and_rejects_invalid_mod_tables() -> Result<()> {
    let root = cluster();
    add_secondary(root.path());
    let room = RoomReader::open(root.path())?;
    let export = |mods: &str| -> Result<_> {
        fs::write(
            root.path().join("forest/save/shardindex"),
            format!("return {{session_id='0123456789ABCDEF',server={{}},enabled_mods={mods}}}"),
        )?;
        let client = ExportOptions {
            client_compatible: true,
            ..Default::default()
        };
        let files = prepare(&room, 1, &client)?.entries;
        lua::parse_return_table(std::str::from_utf8(
            &files[Path::new("Master/save/shardindex")],
        )?)
    };
    for mods in ["{}", "{client_mods_disabled=false}"] {
        assert_eq!(export(mods)?["enabled_mods"], serde_json::json!({}));
    }
    let legacy = "{legacy={config_data={},configuration_options='ignored'}}";
    assert_eq!(export(legacy)?["enabled_mods"], lua::parse_literal(legacy)?);
    for mods in [
        "false",
        "{client_mods_disabled={}}",
        "{legacy=true}",
        "{legacy={config_data='bad',configuration_options={}}}",
    ] {
        assert!(export(mods).is_err(), "{mods}");
    }
    Ok(())
}

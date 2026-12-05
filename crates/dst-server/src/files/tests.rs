use super::*;
use crate::test_support::paused_before_exec;
use rustix::io::{FdFlags, fcntl_getfd};
use std::os::unix::fs::PermissionsExt;

#[test]
fn import_staging_keeps_hardlinked_files_behind_private_directory_permissions() {
    let holder = tempfile::tempdir().unwrap();
    let token = holder.path().join("token");
    std::fs::write(&token, b"private fixture token").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o644)).unwrap();
    let parent = Directory::open(holder.path()).unwrap();
    let staging = parent.import_directory().unwrap();
    std::fs::hard_link(&token, staging.path().join("token")).unwrap();
    assert_eq!(
        staging.path().metadata().unwrap().permissions().mode() & 0o077,
        0
    );
    assert_eq!(
        staging.path().join("token").metadata().unwrap().ino(),
        token.metadata().unwrap().ino()
    );
}

#[test]
fn locking_a_replaced_directory_retries_even_after_import_removed_the_old_root() {
    let staging = tempfile::tempdir().unwrap();
    let path = staging.path().join("room");
    std::fs::create_dir(&path).unwrap();
    let old = RoomReader::open(&path).unwrap();
    let removed = staging.path().join("previous-room");
    std::fs::rename(&path, &removed).unwrap();
    std::fs::create_dir(&path).unwrap();
    std::fs::remove_dir(&removed).unwrap();
    let error = RoomLock::from_reader(old).err().unwrap();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(RoomLock::try_acquire(&path).is_ok());
}

#[test]
fn dropping_room_lock_releases_it_before_an_unrelated_child_executes() {
    let root = tempfile::tempdir().unwrap();
    let lock = RoomLock::try_acquire(root.path()).unwrap();
    // CLOEXEC closes the child's copy only after exec, not when fork returns.
    assert!(
        fcntl_getfd(&lock._lock.file)
            .unwrap()
            .contains(FdFlags::CLOEXEC)
    );
    let resume = paused_before_exec(|| Ok(()));
    drop(lock);
    let reacquired = RoomLock::try_acquire(root.path());
    resume();
    assert!(reacquired.is_ok(), "{:#}", reacquired.err().unwrap());
}

#[test]
fn dropping_an_inherited_room_lock_cannot_unlock_its_parent() {
    let root = tempfile::tempdir().unwrap();
    let lock = RoomLock::try_acquire(root.path()).unwrap();
    // Prepare the copy before fork so Drop never touches the allocator in the child.
    let mut inherited = Some(RoomLock {
        _lock: lock._lock.clone_for_child(),
        reader: RoomReader {
            directory: PathBuf::new(),
            root: lock.root.duplicate().unwrap(),
        },
    });
    let resume = paused_before_exec(move || {
        drop(inherited.take());
        Ok(())
    });
    let second = RoomLock::try_acquire(root.path());
    drop(lock);
    let reacquired = RoomLock::try_acquire(root.path());
    resume();
    assert!(second.is_err(), "child Drop released its parent's lock");
    assert!(reacquired.is_ok(), "parent Drop did not release its lock");
}
use serde_json::json;
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};

fn changes() -> FileChanges {
    BTreeMap::from([
        (
            PathBuf::from("cluster.ini"),
            "[GAMEPLAY]\nmax_players = 12\n".to_owned(),
        ),
        (
            PathBuf::from("A/server.ini"),
            "[SHARD]\nis_master = true\n".to_owned(),
        ),
        (
            PathBuf::from("B/modoverrides.lua"),
            "return {enabled=true}\n".to_owned(),
        ),
    ])
}

#[test]
fn native_data_reads_and_offline_writes_preserve_permissions() {
    let parent = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir_in(parent.path()).unwrap();
    // Exercise administrator edits when the test environment permits a second UID.
    let _ = std::os::unix::fs::chown(root.path(), Some(1001), Some(1001));
    fs::write(root.path().join("adminlist.txt"), "KU_new_game_write\n").unwrap();
    let mut lock = RoomLock::try_acquire(root.path()).unwrap();
    let error = RoomLock::try_acquire(root.path())
        .err()
        .unwrap()
        .downcast::<std::io::Error>()
        .unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(error.raw_os_error(), Some(libc::EWOULDBLOCK));
    let written = lock
        .while_stopped()
        .write_files(changes(), Vec::new(), PermissionFiles::Preserve)
        .unwrap();
    assert_eq!(written.len(), 3);
    let owner = root.path().metadata().unwrap();
    for name in [ROOM_LOCK_FILE, "cluster.ini", "A", "A/server.ini"] {
        let meta = root.path().join(name).metadata().unwrap();
        assert_eq!(
            (meta.uid(), meta.gid()),
            (owner.uid(), owner.gid()),
            "{name}"
        );
    }
    assert_eq!(
        lock.read_ini("cluster.ini").unwrap()["gameplay"]["max_players"],
        "12"
    );
    assert_eq!(
        lock.read_lua_table("B/modoverrides.lua").unwrap(),
        json!({"enabled": true})
    );
    assert_eq!(
        lock.read_text("adminlist.txt").unwrap(),
        "KU_new_game_write\n"
    );
    assert_eq!(
        fs::metadata(root.path().join("A/server.ini"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let ini = lock.read_ini("cluster.ini").unwrap();
    assert_eq!(
        configuration::parse_ini(Path::new("cluster.ini"), &render_ini(&ini).unwrap(), None)
            .unwrap(),
        ini
    );
    assert_eq!(
        lua::parse_return_table(&render_lua_table(&json!({"value": [false, 4, "玩家"]})).unwrap())
            .unwrap(),
        json!({"value": [false, 4, "玩家"]})
    );
    fs::write(
        root.path().join("B/modoverrides.lua"),
        "return dynamic_settings()",
    )
    .unwrap();
    assert!(lock.read_lua_table("B/modoverrides.lua").is_err());
    drop(lock);
    assert!(RoomLock::try_acquire(root.path()).is_ok());
}

#[test]
fn deactivation_removes_only_configuration_and_rejects_save_deletion() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("Caves/save")).unwrap();
    fs::write(
        root.path().join("Caves/server.ini"),
        "[SHARD]\nis_master=false\n",
    )
    .unwrap();
    fs::write(root.path().join("Caves/save/world"), "saved world").unwrap();
    let mut lock = RoomLock::try_acquire(root.path()).unwrap();
    assert_eq!(
        lock.while_stopped()
            .write_files(
                FileChanges::new(),
                vec![PathBuf::from("Caves/server.ini")],
                PermissionFiles::Preserve,
            )
            .unwrap(),
        vec![PathBuf::from("Caves/server.ini")]
    );
    assert!(!root.path().join("Caves/server.ini").exists());
    assert_eq!(
        fs::read_to_string(root.path().join("Caves/save/world")).unwrap(),
        "saved world"
    );
    assert!(
        lock.while_stopped()
            .write_files(
                FileChanges::new(),
                vec![PathBuf::from("Caves/save/world")],
                PermissionFiles::Preserve
            )
            .is_err()
    );
    assert!(lock.read_optional_text("missing/child").unwrap().is_none());
    assert_eq!(lock.shard_directories().unwrap(), vec!["Caves"]);
}

#[test]
fn invalid_input_and_permission_replacement_fail_before_writing() {
    let root = tempfile::tempdir().unwrap();
    let mut lock = RoomLock::try_acquire(root.path()).unwrap();
    for path in [
        "../outside",
        "/outside",
        "a/../outside",
        "a//b",
        "a/./b",
        ".dst-room.lock",
        ".dst.turso",
        ".dst.turso-wal",
        ".dst.turso-tshm",
        ".dst-server.json",
        "adminlist.txt",
    ] {
        assert!(
            lock.while_stopped()
                .write_files(
                    BTreeMap::from([(PathBuf::from(path), "value".to_owned())]),
                    Vec::new(),
                    PermissionFiles::Preserve
                )
                .is_err(),
            "{path}"
        );
    }
    let permissions =
        BTreeMap::from([(PathBuf::from("adminlist.txt"), "KU_explicit\n".to_owned())]);
    lock.while_stopped()
        .write_files(permissions, Vec::new(), PermissionFiles::ReplaceOffline)
        .unwrap();
    assert_eq!(lock.read_text("adminlist.txt").unwrap(), "KU_explicit\n");
    assert!(
        lock.while_stopped()
            .write_files(
                BTreeMap::from([(
                    PathBuf::from("oversized.lua"),
                    "x".repeat(MAX_FILE_BYTES + 1)
                )]),
                Vec::new(),
                PermissionFiles::Preserve
            )
            .is_err()
    );
    assert!(
        lock.while_stopped()
            .write_files(
                BTreeMap::from([
                    (PathBuf::from("a"), "file".to_owned()),
                    (PathBuf::from("a/b"), "child".to_owned())
                ]),
                Vec::new(),
                PermissionFiles::Preserve
            )
            .is_err()
    );
}

#[test]
fn symlinks_are_rejected_during_read_and_write() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("target"), "outside").unwrap();
    symlink(outside.path(), root.path().join("linked")).unwrap();
    symlink(outside.path().join("target"), root.path().join("file-link")).unwrap();
    let mut lock = RoomLock::try_acquire(root.path()).unwrap();
    assert!(lock.read_text("linked/target").is_err());
    assert!(lock.read_text("file-link").is_err());
    let state = root.path().join(STATE_FILE);
    symlink("missing", &state).unwrap();
    assert!(lock.read_state().is_err());
    assert!(lock.update_state(|_| Ok(())).is_err());
    assert!(state.is_symlink());
    for path in ["linked/target", "file-link"] {
        assert!(
            lock.while_stopped()
                .write_files(
                    BTreeMap::from([(PathBuf::from(path), "changed".to_owned())]),
                    Vec::new(),
                    PermissionFiles::Preserve
                )
                .is_err()
        );
    }
    assert_eq!(
        fs::read_to_string(outside.path().join("target")).unwrap(),
        "outside"
    );
    let links = tempfile::tempdir().unwrap();
    symlink(root.path(), links.path().join("room")).unwrap();
    assert!(RoomLock::try_acquire(links.path().join("room")).is_err());
}

#[test]
fn setting_driver_options_preserves_room_state_and_updates_shard_launch_files() {
    let root = tempfile::tempdir().unwrap();
    let current = root.path().join(STATE_FILE);
    let state =
        r#"{"policy":{"idle_regeneration":false},"recovery":{"phase":"used","shards":["Master"]}}"#;
    fs::write(&current, state).unwrap();
    let room = RoomLock::try_acquire(root.path()).unwrap();
    for shard in ["Master", "Caves"] {
        let directory = root.path().join(shard);
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("server.ini"), "").unwrap();
        fs::write(directory.join("dst_server_driver.json"), "old launch").unwrap();
    }
    let nonce = crate::driver::DriverOptions::default()
        .save(&room, ["Master", "Caves"])
        .unwrap();
    for shard in ["Master", "Caves"] {
        let file = root.path().join(shard).join("dst_server_driver.json");
        let launch: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(
            launch,
            json!({"driver":{"nonce":nonce,"recording":{"statistics":true,"game_logs":true}}})
        );
    }
    assert_eq!(fs::read_to_string(current).unwrap(), state);
}

#[test]
fn removing_the_last_setting_keeps_unlocked_readers_working() {
    let root = tempfile::tempdir().unwrap();
    let mut lock = RoomLock::try_acquire(root.path()).unwrap();
    let reader = RoomReader::open(root.path()).unwrap();
    let path = root.path().join(STATE_FILE);
    fs::write(&path, "{}").unwrap();
    let defaults = policy::Policy::default();
    defaults.save(&mut lock).unwrap();
    assert!(!path.exists());
    let custom = policy::Policy {
        mod_auto_update: false,
        ..Default::default()
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..64 {
                custom.save(&mut lock).unwrap();
                defaults.save(&mut lock).unwrap();
            }
        });
        for _ in 0..1024 {
            let current = policy::Policy::load(&reader).unwrap();
            assert!(current == defaults || current == custom);
        }
    });
    assert!(!path.exists());
}

#[test]
fn state_updates_preserve_other_fields_and_report_bad_data() {
    let root = tempfile::tempdir().unwrap();
    let mut lock = RoomLock::try_acquire(root.path()).unwrap();
    lock.update_state(|control| {
        control.insert("policy".into(), json!({"mod_auto_update": true}));
        Ok(())
    })
    .unwrap();
    lock.update_state(|control| {
        control.insert(
            "recovery".into(),
            json!({"phase":"used","shards":["Master"]}),
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(
        Value::Object(lock.read_state().unwrap()),
        json!({"policy": {"mod_auto_update": true}, "recovery": {"phase":"used","shards":["Master"]}})
    );
    let inode = fs::metadata(root.path().join(STATE_FILE)).unwrap().ino();
    lock.update_state(|_| Ok(())).unwrap();
    assert_eq!(
        fs::metadata(root.path().join(STATE_FILE)).unwrap().ino(),
        inode
    );
    let path = root.path().join(STATE_FILE);
    for source in [
        "{broken PRIVATE_SECRET",
        r#"["PRIVATE_SECRET"]"#,
        r#"{"policy":"PRIVATE_SECRET","policy":{}}"#,
        r#"{"policy":{"key":"PRIVATE_SECRET","key":0}}"#,
        r#"{"policy":{"key":"PRIVATE_SECRET","\u006bey":0}}"#,
    ] {
        fs::write(&path, source).unwrap();
        let error = lock.read_state().unwrap_err();
        assert!(!format!("{error:#}").contains("PRIVATE_SECRET"));
        assert!(
            lock.update_state(|control| {
                control.clear();
                Ok(())
            })
            .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), source.as_bytes());
    }
}

use super::*;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::{net::UnixStream, process::CommandExt};
use std::process::Command;
use std::time::Duration;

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

fn paused_before_exec(
    mut action: impl FnMut() -> std::io::Result<()> + Send + Sync + 'static,
) -> (
    UnixStream,
    std::thread::JoinHandle<std::process::ExitStatus>,
) {
    let (mut parent, child) = UnixStream::pair().unwrap();
    parent
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let parent_fd = parent.as_raw_fd();
    let launched = std::thread::spawn(move || {
        let mut command = Command::new("/bin/true");
        // SAFETY: these test actions and callbacks use only async-signal-safe
        // descriptor calls, with no allocation or inherited mutex access.
        unsafe {
            command.pre_exec(move || {
                libc::close(parent_fd);
                action()?;
                let mut byte = 1_u8;
                if libc::write(child.as_raw_fd(), (&byte as *const u8).cast(), 1) != 1
                    || libc::read(child.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) != 1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.status().unwrap()
    });
    parent.read_exact(&mut [0]).unwrap();
    (parent, launched)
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
    // SAFETY: the lock owns the queried descriptor; F_GETFD has no side effects.
    assert_ne!(
        unsafe { libc::fcntl(lock._lock.raw_parts().0, libc::F_GETFD) } & libc::FD_CLOEXEC,
        0
    );
    let (mut parent, launched) = paused_before_exec(|| Ok(()));
    drop(lock);
    let reacquired = RoomLock::try_acquire(root.path());
    parent.write_all(&[1]).unwrap();
    assert!(launched.join().unwrap().success());
    assert!(reacquired.is_ok(), "{:#}", reacquired.err().unwrap());
}

#[test]
fn dropping_an_inherited_room_lock_cannot_unlock_its_parent() {
    let root = tempfile::tempdir().unwrap();
    let lock = RoomLock::try_acquire(root.path()).unwrap();
    let (lock_fd, owner_pid) = lock._lock.raw_parts();
    let directory_fd = lock.root.0.as_raw_fd();
    let (mut parent, launched) = paused_before_exec(move || {
        // Reconstruct the inherited guard with an empty path so Drop performs
        // no allocation/deallocation in the child. dup, getpid, flock and close
        // are async-signal-safe and refer to the same inherited lock description.
        // SAFETY: the parent retains both descriptors throughout this callback.
        let directory_fd = unsafe { libc::dup(directory_fd) };
        if directory_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: dup returned a newly owned descriptor.
        let directory = unsafe { File::from_raw_fd(directory_fd) };
        // SAFETY: the parent retains the source lock descriptor.
        let lock_fd = unsafe { libc::dup(lock_fd) };
        if lock_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        drop(RoomLock {
            // SAFETY: dup returned a newly owned descriptor.
            _lock: unsafe { ProcessFileLock::from_raw_parts(lock_fd, owner_pid) },
            reader: RoomReader {
                directory: PathBuf::new(),
                root: Directory(directory),
            },
        });
        Ok(())
    });
    let second = RoomLock::try_acquire(root.path());
    parent.write_all(&[1]).unwrap();
    assert!(launched.join().unwrap().success());
    assert!(second.is_err(), "child Drop released its parent's lock");
    drop(lock);
    assert!(RoomLock::try_acquire(root.path()).is_ok());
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
    let root = tempfile::tempdir().unwrap();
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
        configuration::Ini::parse(Path::new("cluster.ini"), &render_ini(&ini).unwrap(), None)
            .unwrap()
            .into_sections(),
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
    let state = r#"{"policy":{"idle_regeneration":false},"recovery":{"restarts_used":2}}"#;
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
            json!({"driver":{"nonce":nonce,"profile":"play","control":{}}})
        );
    }
    assert_eq!(fs::read_to_string(current).unwrap(), state);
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
        control.insert("recovery".into(), json!({"restarts_used": 1}));
        Ok(())
    })
    .unwrap();
    assert_eq!(
        Value::Object(lock.read_state().unwrap()),
        json!({"policy": {"mod_auto_update": true}, "recovery": {"restarts_used": 1}})
    );
    let inode = fs::metadata(root.path().join(STATE_FILE)).unwrap().ino();
    lock.update_state(|_| Ok(())).unwrap();
    assert_eq!(
        fs::metadata(root.path().join(STATE_FILE)).unwrap().ino(),
        inode
    );
    fs::write(root.path().join(STATE_FILE), "{broken PRIVATE_SECRET").unwrap();
    let error = lock.read_state().unwrap_err().to_string();
    assert!(!error.contains("PRIVATE_SECRET"));
    assert!(lock.update_state(|_| Ok(())).is_err());
    assert_eq!(
        fs::read_to_string(root.path().join(STATE_FILE)).unwrap(),
        "{broken PRIVATE_SECRET"
    );
}

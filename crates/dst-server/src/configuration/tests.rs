use super::*;
use std::fs;
use tempfile::TempDir;

fn cluster(count: usize) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("cluster.ini"),
        format!(
            "[SHARD]\nshard_enabled = {}\nmaster_ip = localhost\ncluster_key = PRIVATE # ; VALUE\n",
            count > 1
        ),
    )
    .unwrap();
    for index in 0..count {
        let path = root.path().join(if index == 0 {
            "Z主世界".to_owned()
        } else {
            format!("world-{index}")
        });
        fs::create_dir(&path).unwrap();
        fs::write(path.join("server.ini"), format!("[SHARD]\nis_master = {}\nname = World {index}\nid = {}\n[NETWORK]\nserver_port = {}\n[STEAM]\nmaster_server_port = {}\n", index == 0, index + 1, 12000 + index, 27016 + index)).unwrap();
        fs::write(
            path.join("modoverrides.lua"),
            "return make_dynamic_mod_settings()",
        )
        .unwrap();
        fs::write(
            path.join("worldgenoverride.lua"),
            "broken Lua is not topology",
        )
        .unwrap();
    }
    root
}

fn replace(root: &Path, path: &str, from: &str, to: &str) {
    let path = root.join(path);
    fs::write(&path, fs::read_to_string(&path).unwrap().replace(from, to)).unwrap();
}

#[test]
fn discovers_one_two_and_five_arbitrary_shards_without_loading_lua() {
    for count in [1, 2, 5] {
        let root = cluster(count);
        let topology = discover(root.path()).unwrap();
        assert_eq!(topology.shards.len(), count);
        assert_eq!(topology.master().name, "Z主世界");
        assert_eq!(topology.master_port, 10888);
        assert!(!format!("{topology:?}").contains("PRIVATE"));
        assert!(
            !serde_json::to_string(&topology)
                .unwrap()
                .contains("PRIVATE")
        );
        assert_eq!(
            topology
                .shards
                .iter()
                .skip(1)
                .map(|shard| &shard.name)
                .collect::<Vec<_>>(),
            (1..count)
                .map(|index| format!("world-{index}"))
                .collect::<Vec<_>>()
                .iter()
                .collect::<Vec<_>>()
        );
    }
}

fn discover_for_launch(directory: &Path) -> crate::model::Result<Cluster> {
    let room = lock_for_launch(directory)?;
    launch_topology(&room)
}

#[test]
fn cold_start_requires_the_index_of_an_existing_world_before_any_shard_runs() {
    let root = cluster(2);
    let save = root.path().join("world-1/save");
    let index = save.join("shardindex");
    let session = save.join("session/OLD");
    assert!(discover_for_launch(root.path()).is_ok());
    fs::create_dir_all(&session).unwrap();
    fs::write(session.join("0000000001"), "existing world").unwrap();
    for contents in [
        None,
        Some("broken"),
        Some("return {server={}}"),
        Some("return {server={},session_id='OTHER'}"),
        Some("return {server={},session_id='../OLD'}"),
    ] {
        if let Some(contents) = contents {
            fs::write(&index, contents).unwrap();
        }
        let error = discover_for_launch(root.path()).unwrap_err();
        assert!(
            error.message.contains(&index.display().to_string()),
            "{error}"
        );
    }
    fs::write(&index, "return {server={},session_id='OLD'}").unwrap();
    fs::create_dir(save.join("session/RETIRED")).unwrap();
    assert!(discover_for_launch(root.path()).is_ok());
    fs::write(session.join("0000000002"), []).unwrap();
    assert!(
        discover_for_launch(root.path())
            .unwrap_err()
            .message
            .contains("OLD/0000000002")
    );
    assert_eq!(
        fs::read(session.join("0000000001")).unwrap(),
        b"existing world"
    );
}

#[test]
fn a_recorded_world_cannot_be_replaced_by_first_boot_after_all_saves_disappear() {
    let root = cluster(1);
    for field in ["closed_activity", "activity"] {
        let mut state = serde_json::json!({"policy_state": crate::policy::PolicyState::default()});
        state["policy_state"][field] = serde_json::json!({
            "sessions":{"Z主世界":"OLD"}, "last_active_at":"2026-01-02T00:00:00Z"
        });
        fs::write(
            root.path().join(files::STATE_FILE),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
        let error = discover_for_launch(root.path()).unwrap_err();
        assert!(
            error.message.contains("Z主世界/save/shardindex") && error.message.contains("OLD"),
            "{field}: {error}"
        );
    }
    assert!(!root.path().join("Z主世界/save").exists());
}

#[test]
fn only_still_configured_participants_require_a_world_after_recovery() {
    let root = cluster(2);
    let state = root.path().join(files::STATE_FILE);
    fs::write(
        &state,
        r#"{"recovery":{"phase":"used","shards":["Z主世界","retired"]}}"#,
    )
    .unwrap();
    let error = discover_for_launch(root.path()).unwrap_err();
    assert!(error.message.contains("Z主世界/save/shardindex"), "{error}");

    let save = root.path().join("Z主世界/save");
    let new_session = save.join("session/REGENERATED");
    fs::create_dir_all(&new_session).unwrap();
    fs::write(
        save.join("shardindex"),
        r#"return {server={},session_id="REGENERATED"}"#,
    )
    .unwrap();
    fs::write(new_session.join("0000000001"), b"new world").unwrap();
    discover_for_launch(root.path()).unwrap();
    assert!(!root.path().join("world-1/save").exists());

    fs::remove_dir_all(save).unwrap();
    fs::write(&state, r#"{"recovery":{"used":true}}"#).unwrap();
    discover_for_launch(root.path()).unwrap();
}

#[test]
fn game_storage_accepts_recycled_sessions_and_rejects_misplaced_shard_configuration() {
    let root = cluster(1);
    for name in ["trash", "Agreements", "Trash"] {
        let storage = root.path().join(name);
        let recycled = storage.join("1700000000_0123456789ABCDEF");
        fs::create_dir_all(&recycled).unwrap();
        fs::write(recycled.join("server.ini"), "old data").unwrap();
        assert_eq!(discover_for_launch(root.path()).unwrap().shards.len(), 1);
        let marker = storage.join("server.ini");
        fs::write(&marker, [0xff]).unwrap();
        let error = discover_for_launch(root.path()).unwrap_err();
        assert_eq!(error.code, crate::model::ErrorCode::Invalid);
        assert!(error.message.contains(&format!("{name}/server.ini")));
        assert_eq!(fs::read(&marker).unwrap(), [0xff]);
        fs::remove_file(marker).unwrap();
    }
    let root = cluster(1);
    fs::write(root.path().join("trash"), b"misplaced file").unwrap();
    assert!(
        discover_for_launch(root.path())
            .unwrap_err()
            .message
            .contains("trash must be a directory")
    );
    let root = cluster(1);
    let bans = root.path().join("banned_mods.txt");
    fs::write(&bans, b"").unwrap();
    assert_eq!(discover_for_launch(root.path()).unwrap().shards.len(), 1);
    fs::remove_file(&bans).unwrap();
    fs::create_dir(&bans).unwrap();
    fs::write(bans.join("server.ini"), b"").unwrap();
    assert!(
        discover_for_launch(root.path())
            .unwrap_err()
            .message
            .contains("banned_mods.txt/server.ini")
    );
}

#[test]
fn permits_single_world_native_defaults_and_implicit_secondary_id() {
    let root = cluster(1);
    fs::write(root.path().join("cluster.ini"), "").unwrap();
    fs::write(root.path().join("Z主世界/server.ini"), "").unwrap();
    let topology = discover(root.path()).unwrap();
    assert_eq!(topology.master().server_port, 10999);
    let root = cluster(2);
    replace(root.path(), "world-1/server.ini", "id = 2\n", "");
    assert_eq!(discover(root.path()).unwrap().shards[1].id, None);
}

#[test]
fn rejects_incoherent_topology() {
    for (path, from, to, message) in [
        (
            "cluster.ini",
            "shard_enabled = true",
            "shard_enabled = false",
            "shard_enabled",
        ),
        (
            "cluster.ini",
            "shard_enabled = true",
            "shard_enabled = yes",
            "true or false",
        ),
        ("cluster.ini", "shard_enabled = true\n", "", "shard_enabled"),
        (
            "cluster.ini",
            "cluster_key = PRIVATE # ; VALUE",
            "cluster_key =",
            "cluster_key",
        ),
        (
            "cluster.ini",
            "cluster_key = PRIVATE # ; VALUE\n",
            "",
            "cluster_key",
        ),
        (
            "cluster.ini",
            "master_ip = localhost",
            "master_ip = 0.0.0.0",
            "master_ip",
        ),
        (
            "cluster.ini",
            "master_ip = localhost",
            "master_ip = http://localhost",
            "master_ip",
        ),
        ("cluster.ini", "master_ip = localhost\n", "", "master_ip"),
        (
            "world-1/server.ini",
            "is_master = false",
            "is_master = true",
            "id",
        ),
        ("world-1/server.ini", "is_master = false\n", "", "is_master"),
        ("world-1/server.ini", "id = 2", "id = 1", "id"),
        (
            "world-1/server.ini",
            "id = 2",
            "id = 4294967296",
            "4294967295",
        ),
        ("world-1/server.ini", "name = World 1", "name =", "name"),
        (
            "world-1/server.ini",
            "server_port = 12001",
            "server_port = 27016",
            "UDP port",
        ),
        (
            "world-1/server.ini",
            "server_port = 12001",
            "server_port = 10888",
            "master_port",
        ),
        (
            "world-1/server.ini",
            "server_port = 12001",
            "server_port = 1023",
            "1024",
        ),
        (
            "world-1/server.ini",
            "server_port = 12001",
            "server_port = 65536",
            "65535",
        ),
        (
            "world-1/server.ini",
            "id = 2",
            "id = 2\nmaster_port = 13000",
            "master_port",
        ),
        (
            "world-1/server.ini",
            "id = 2",
            "id = 2\ncluster_key = different",
            "cluster_key",
        ),
        (
            "world-1/server.ini",
            "id = 2",
            "id = 2\nunknown = value",
            "unknown topology option",
        ),
        (
            "world-1/server.ini",
            "master_server_port = 27017",
            "master_server_port = 27017\nauthentication_port = 8766",
            "unknown topology option",
        ),
        ("world-2/server.ini", "id = 3", "id = 2", "unique"),
    ] {
        let root = cluster(5);
        replace(root.path(), path, from, to);
        let error = format!("{:#}", discover(root.path()).unwrap_err());
        assert!(error.contains(message), "expected {message}: {error}");
        assert!(!error.contains("PRIVATE"));
    }
}

#[test]
fn rejects_malformed_ini_without_disclosing_values() {
    for source in [
        "cluster_key = PRIVATE_SECRET",
        "[SHARD]\ncluster_key PRIVATE_SECRET",
        "[SHARD]\ncluster_key = PRIVATE_SECRET\nCLUSTER_KEY = PRIVATE_SECRET",
        "[SHARD]\ncluster_key = PRIVATE_SECRET\n[shard]",
        "[SHARD]\ncluster_key = PRIVATE_SECRET\0",
        "[DEFAULT]\ncluster_key = PRIVATE_SECRET",
    ] {
        let root = cluster(1);
        fs::write(root.path().join("cluster.ini"), source).unwrap();
        let error = format!("{:#}", discover(root.path()).unwrap_err());
        assert!(error.contains("cluster.ini at line"), "{error}");
        assert!(!error.contains("PRIVATE_SECRET"));
    }
}

#[test]
fn preserves_inline_comment_characters_in_secrets() {
    let root = cluster(2);
    replace(
        root.path(),
        "world-1/server.ini",
        "id = 2",
        "id = 2\ncluster_key = PRIVATE # ; DIFFERENT",
    );
    assert!(
        discover(root.path())
            .unwrap_err()
            .to_string()
            .contains("cluster_key")
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_in_root_shard_and_ini_paths() {
    use std::os::unix::fs::symlink;
    for path in ["cluster.ini", "Z主世界", "world-1/server.ini"] {
        let root = cluster(2);
        let target = root.path().join(path);
        let moved = root.path().join(".original");
        fs::rename(&target, &moved).unwrap();
        symlink(&moved, &target).unwrap();
        assert!(format!("{:#}", discover(root.path()).unwrap_err()).contains("symlink"));
    }
    let root = cluster(1);
    let links = tempfile::tempdir().unwrap();
    assert_eq!(
        discover(root.path().join("Z主世界/..")).unwrap().directory,
        root.path()
    );
    symlink(root.path(), links.path().join("room")).unwrap();
    symlink(root.path(), root.path().join("Z主世界/link")).unwrap();
    assert!(discover(root.path().join("Z主世界/link/../..")).is_err());
    assert!(
        discover(links.path().join("room"))
            .unwrap_err()
            .to_string()
            .contains("symlink")
    );
}

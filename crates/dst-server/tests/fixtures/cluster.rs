#![allow(dead_code)]

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::json;

pub(crate) const GAME: &str = include_str!("game.py");

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(0);

/// Atomically write an executable script in a short-lived child so concurrent
/// `fork()` calls in other test threads never inherit a writable FD (`ETXTBSY`).
pub(crate) fn write_executable(path: &Path, body: impl AsRef<[u8]>) {
    let parent = path.parent().expect("executable path has parent");
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".tmp-exec-{}-{seq}", std::process::id()));
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            "cat > \"$2\" && chmod 700 \"$2\" && mv -f \"$2\" \"$1\"",
            "--",
        ])
        .arg(path)
        .arg(&tmp)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn executable fixture writer");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_ref())
        .unwrap();
    assert!(
        child.wait().unwrap().success(),
        "failed to write executable fixture {}",
        path.display()
    );
}

/// Populate a multi-shard cluster directory, optionally pre-seeding native saves.
pub(crate) fn create_cluster(
    root: &Path,
    cluster_key: &str,
    shards: &[(&str, u16, u16)],
    with_saves: bool,
) {
    fs::create_dir_all(root).unwrap();
    if with_saves {
        fs::write(root.join("cluster_token.txt"), "").unwrap();
    }
    fs::write(
        root.join("cluster.ini"),
        format!(
            "[SHARD]\nshard_enabled=true\nmaster_port=19000\nmaster_ip=127.0.0.1\ncluster_key={cluster_key}\n"
        ),
    )
    .unwrap();
    for &(name, id, port) in shards {
        let shard_dir = root.join(name);
        fs::create_dir(&shard_dir).unwrap();
        if with_saves {
            let save = shard_dir.join(format!("save/session/S_{name}"));
            fs::create_dir_all(&save).unwrap();
            let index = json!({
                "session_id": format!("S_{name}"),
                "server": {},
                "world": {"options": {
                    "id": "CUSTOM", "name": name, "desc": "",
                    "location": if id == 1 { "forest" } else { "cave" },
                    "overrides": {"task_set": if id == 1 { "default" } else { "cave_default" }},
                }},
            });
            fs::write(
                shard_dir.join("save/shardindex"),
                format!(
                    "KLEI     1 return {}",
                    dst_server::lua::render_literal(&index).unwrap()
                ),
            )
            .unwrap();
            for snap in 1..=4 {
                fs::write(save.join(format!("{snap:010}")), "native-save").unwrap();
                fs::write(
                    save.join(format!("{snap:010}.meta")),
                    format!(
                        "KLEI 1 return {{ clock={{ cycles={} }} }}\0",
                        if snap >= 3 { 2 } else { 1 }
                    ),
                )
                .unwrap();
            }
        }
        fs::write(
            shard_dir.join("server.ini"),
            format!(
                "[NETWORK]\nserver_port={port}\n[SHARD]\nis_master={}\nid={id}\nname={name}\n[STEAM]\nmaster_server_port={}\n",
                id == 1,
                port + 1
            ),
        )
        .unwrap();
    }
}

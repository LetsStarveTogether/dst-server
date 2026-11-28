//! Native save names and the evidence required to load an existing shard.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::{
    configuration::Cluster,
    files::{self, RoomLock, RoomReader},
    lua,
    policy::PolicyState,
};

pub(crate) fn indexed_session(index: &Value) -> Result<Option<&str>> {
    ensure!(
        index["server"].is_object(),
        "shard index must contain a server table"
    );
    let session = match index.get("session_id") {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value
            .as_str()
            .context("shard session ID must be a string")?,
    };
    if session.is_empty() {
        return Ok(None);
    }
    ensure!(
        session.len() <= 128
            && !session.chars().any(char::is_control)
            && files::relative_components(Path::new(session))?.len() == 1,
        "invalid shard session ID"
    );
    Ok(Some(session))
}

pub(crate) fn checked_snapshot_id(name: &str) -> Result<Option<u64>> {
    if name.len() != 10 || !name.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(None);
    }
    let id = name
        .parse::<u32>()
        .context("invalid native snapshot number")?;
    ensure!(id > 0, "snapshot number must be positive");
    Ok(Some(u64::from(id)))
}

pub(crate) fn snapshot_id(name: &str) -> Option<u64> {
    checked_snapshot_id(name).ok().flatten()
}

pub(crate) fn raw_player_id(name: &str) -> Option<&str> {
    name.starts_with("KU_").then(|| {
        if name.len() == 12 {
            name.strip_suffix('_').unwrap_or(name)
        } else {
            name
        }
    })
}

pub(crate) fn read_indexed_session(room: &RoomLock, shard: &str) -> Result<Option<String>> {
    let index = Path::new(shard).join("save/shardindex");
    let read = || -> Result<Option<String>> {
        let Some(source) = room.read_optional_text(&index)? else {
            return Ok(None);
        };
        Ok(indexed_session(&lua::parse_return_table(&source)?)?.map(str::to_owned))
    };
    read().with_context(|| format!("read {}", room.directory().join(index).display()))
}

fn check_indexed_world(room: &RoomReader, directory: &Path) -> Result<()> {
    let display = room.directory().join(directory);
    let mut latest = None;
    for (name, _) in room
        .list_directory(directory)
        .with_context(|| format!("open selected session {}", display.display()))?
    {
        if let Some(id) = checked_snapshot_id(&name)
            .with_context(|| format!("inspect {}", display.join(&name).display()))?
        {
            latest = latest.max(Some(id));
        }
    }
    let id = latest.with_context(|| format!("{} has no world snapshot", display.display()))?;
    let file = directory.join(format!("{id:010}"));
    let length = room
        .open_regular(&file)
        .and_then(|file| Ok(file.metadata()?.len()))
        .with_context(|| format!("read {}", room.directory().join(&file).display()))?;
    ensure!(
        length > 0,
        "empty world snapshot {}",
        room.directory().join(file).display()
    );
    Ok(())
}

pub(crate) fn check_worlds(room: &RoomLock, cluster: &Cluster) -> Result<()> {
    let mut policy = None;
    for shard in &cluster.shards {
        let save = Path::new(&shard.name).join("save");
        let index = save.join("shardindex");
        let absolute = room.directory().join(&index);
        let session = read_indexed_session(room, &shard.name)?;
        let sessions = save.join("session");
        if let Some(session) = session {
            check_indexed_world(room, &sessions.join(&session))
                .with_context(|| format!("{} selects session {session}", absolute.display()))?;
            continue;
        }
        if room.entry_type(&sessions)?.is_some() {
            let existing = room.list_directory(&sessions).with_context(|| {
                format!("inspect {}", room.directory().join(&sessions).display())
            })?;
            ensure!(
                existing.is_empty(),
                "{} selects no session but {} contains existing entries",
                absolute.display(),
                room.directory().join(&sessions).display()
            );
        }
        for marker in ["saveindex", "shardindex_time"] {
            let marker = save.join(marker);
            ensure!(
                room.entry_type(&marker)?.is_none(),
                "{} selects no session but {} exists",
                absolute.display(),
                room.directory().join(marker).display()
            );
        }
        if policy.is_none() {
            policy = Some(PolicyState::load(room).with_context(|| {
                format!(
                    "read {}",
                    room.directory().join(files::STATE_FILE).display()
                )
            })?);
        }
        if let Some(previous) = policy
            .as_ref()
            .and_then(|state| state.recorded_session(&shard.name))
        {
            anyhow::bail!(
                "{} selects no session for previously observed world {previous}",
                absolute.display()
            );
        }
    }
    Ok(())
}

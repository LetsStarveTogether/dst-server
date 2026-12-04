//! Native save names and the evidence required to load an existing shard.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::{
    configuration::Cluster,
    files::{self, RoomReader},
    lua,
    policy::PolicyState,
    recovery::RecoveryState,
};

pub(crate) fn indexed_session(index: &Value) -> Result<Option<&str>> {
    ensure!(
        index["server"].is_object(),
        "shard index must contain a server table"
    );
    let session = index.get("session_id").filter(|value| !value.is_null());
    checked_session(
        session
            .map(|value| value.as_str().context("shard session ID must be a string"))
            .transpose()?,
    )
}

pub(crate) fn checked_session<S: AsRef<str>>(session: Option<S>) -> Result<Option<S>> {
    let Some(id) = session
        .as_ref()
        .map(AsRef::as_ref)
        .filter(|id| !id.is_empty())
    else {
        return Ok(None);
    };
    ensure!(
        id.len() <= 128
            && !id.chars().any(char::is_control)
            && files::relative_components(Path::new(id))?.len() == 1,
        "invalid shard session ID"
    );
    Ok(session)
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

/// DST reports world files relative to either the shard or its save directory.
pub(crate) fn snapshot_file(shard: &str, session: &str, file: &str) -> Result<(u64, PathBuf)> {
    let relative = file.strip_prefix("save/").unwrap_or(file);
    let parts = files::relative_components(Path::new(relative))?;
    let ["session", world, name] = parts.as_slice() else {
        anyhow::bail!("invalid native world path");
    };
    ensure!(
        *world == session && session.len() <= 128 && !session.chars().any(char::is_control),
        "native world path does not belong to its session"
    );
    let id = checked_snapshot_id(name)?.context("invalid native world snapshot number")?;
    Ok((id, Path::new(shard).join("save").join(relative)))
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

pub(crate) fn read_indexed_session(room: &RoomReader, shard: &str) -> Result<Option<String>> {
    let index = Path::new(shard).join("save/shardindex");
    let read = || -> Result<Option<String>> {
        let Some(source) = room.read_optional_text(&index)? else {
            return Ok(None);
        };
        checked_session(lua::shard_session_id(&source)?)
    };
    read().with_context(|| format!("read {}", room.directory().join(index).display()))
}

pub(crate) fn latest_snapshot<'a>(
    directory: &Path,
    names: impl IntoIterator<Item = &'a str>,
    file_size: impl FnOnce(&str) -> Result<u64>,
) -> Result<u64> {
    let mut latest = None;
    for name in names {
        if let Some(id) = checked_snapshot_id(name)
            .with_context(|| format!("inspect {}", directory.join(name).display()))?
        {
            latest = latest.max(Some(id));
        }
    }
    let id = latest.with_context(|| format!("{} has no world snapshot", directory.display()))?;
    let name = format!("{id:010}");
    let path = directory.join(&name);
    let size =
        file_size(&name).with_context(|| format!("read world snapshot {}", path.display()))?;
    ensure!(size > 0, "empty world snapshot {}", path.display());
    Ok(id)
}

pub(crate) fn latest_world(room: &RoomReader, directory: &Path) -> Result<u64> {
    let display = room.directory().join(directory);
    let entries = room
        .list_directory(directory)
        .with_context(|| format!("open selected session {}", display.display()))?;
    latest_snapshot(
        &display,
        entries.iter().map(|(name, _)| name.as_str()),
        |name| Ok(room.open_regular(directory.join(name))?.metadata()?.len()),
    )
}

/// Return whether the remembered snapshot is still the head. A missing head is not a rollback decision.
pub(crate) fn still_latest(path: &Path, recorded: u64, latest: u64) -> Result<bool> {
    ensure!(
        latest >= recorded,
        "recorded failed world {} is newer than the latest remaining world {latest:010}",
        path.display()
    );
    Ok(latest == recorded)
}

#[derive(Default)]
pub(crate) struct WorldHistory {
    root: PathBuf,
    recovery: RecoveryState,
    document: Option<Result<serde_json::Map<String, Value>>>,
}

impl WorldHistory {
    pub(crate) fn read<'a>(
        room: &RoomReader,
        shards: impl Iterator<Item = &'a str>,
        nonempty: impl Fn(&Path) -> bool,
    ) -> Result<Self> {
        let mut history = Self {
            root: room.directory().to_owned(),
            ..Self::default()
        };
        // A complete native save remains available for backup even when its private
        // control record cannot be read. An empty shard needs that record to be trustworthy.
        history.document = Some(room.read_state().and_then(|document| {
            history.recovery = crate::recovery::decode(&document)?;
            Ok(document)
        }));
        history.recovery.check_source(room, shards, nonempty)?;
        Ok(history)
    }

    fn activity_session(&self, shard: &str) -> Result<Option<String>> {
        let Some(document) = &self.document else {
            return Ok(None);
        };
        let policy = document
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))
            .and_then(PolicyState::from_document)
            .with_context(|| format!("read {}", self.root.join(files::STATE_FILE).display()))?;
        Ok(policy.recorded_session(shard).map(str::to_owned))
    }

    pub(crate) fn check_shard(
        &self,
        shard: &str,
        session: Option<&str>,
        latest: impl FnOnce(&Path) -> Result<u64>,
        has_children: impl FnOnce(&Path) -> Result<bool>,
        mut exists: impl FnMut(&Path) -> Result<bool>,
    ) -> Result<()> {
        let save = Path::new(shard).join("save");
        let sessions = save.join("session");
        let index = self.root.join(&save).join("shardindex");
        let recorded = self.recovery.world_evidence(shard)?;
        if let Some(session) = session {
            let directory = sessions.join(session);
            let head = latest(&directory)
                .with_context(|| format!("{} selects session {session}", index.display()))?;
            if let Some((known, floor)) = recorded {
                ensure!(
                    session == known,
                    "{} selects a different session than the recorded world {known}",
                    index.display()
                );
                if let Some(id) = floor {
                    still_latest(
                        &self.root.join(directory).join(format!("{id:010}")),
                        id,
                        head,
                    )?;
                }
            }
            return Ok(());
        }
        ensure!(
            !has_children(&sessions)?,
            "{} has no active session but {} contains existing entries",
            index.display(),
            self.root.join(&sessions).display()
        );
        for name in ["saveindex", "shardindex_time"] {
            let marker = save.join(name);
            ensure!(
                !exists(&marker)?,
                "{} selects no session but {} exists",
                index.display(),
                self.root.join(marker).display()
            );
        }
        let previous = match recorded {
            Some((session, _)) => Some(session.to_owned()),
            None => self.activity_session(shard)?,
        };
        if let Some(previous) = previous {
            anyhow::bail!(
                "{} selects no session for previously observed world {previous}",
                index.display()
            );
        }
        ensure!(
            !matches!(&self.recovery, RecoveryState::Used { shards } if shards.contains(shard)),
            "{} selects no session for a previously recovered shard",
            index.display()
        );
        Ok(())
    }
}

pub(crate) fn check_worlds(room: &RoomReader, cluster: &Cluster) -> Result<()> {
    let history = WorldHistory::read(
        room,
        cluster.shards.iter().map(|shard| shard.name.as_str()),
        |path| crate::recovery::nonempty_world_file(room, path),
    )?;
    for shard in &cluster.shards {
        let session = read_indexed_session(room, &shard.name)?;
        history.check_shard(
            &shard.name,
            session.as_deref(),
            |directory| latest_world(room, directory),
            |directory| {
                Ok(room.entry_type(directory)?.is_some()
                    && !room
                        .list_directory(directory)
                        .with_context(|| {
                            format!("inspect {}", room.directory().join(directory).display())
                        })?
                        .is_empty())
            },
            |path| Ok(room.entry_type(path)?.is_some()),
        )?;
    }
    Ok(())
}

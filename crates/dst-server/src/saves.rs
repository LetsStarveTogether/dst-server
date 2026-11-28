//! Native save names and the evidence required to load an existing shard.

pub(crate) mod inspect;
pub(crate) mod klei;
pub(crate) mod player;
mod save;
pub(crate) mod snapshot;
pub(crate) mod world;

pub use inspect::{
    SaveInspection, ShardSummary, inspect, inspect_world, list_players, query_entities,
};
pub use klei::{DecodedKlei, KleiEncoding, decode_klei, encode_klei};
pub use player::{PlayerData, PlayerSnapshotState, PlayerSummary, parse_player};
pub use save::Save;
pub use snapshot::SnapshotRef;
pub use world::{
    EntityFilter, EntityQueryResult, SavedEntity, WorldClock, WorldSeason, WorldSummary,
    parse_world, parse_world_entities,
};

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    configuration::Cluster,
    driver::Runtime,
    files::{self, RoomReader},
    model::{self, Error, ErrorCode, MAX_SAFE_INTEGER},
    policy::PolicyState,
    recovery::{RecoveryState, Snapshot},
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

// Secondary shards receive the master's snapshot as a net_uint and ignore zero.
pub(crate) fn valid_save_target(id: u64) -> bool {
    (1..=u64::from(u32::MAX)).contains(&id)
}

/// Sample the master first. A coordinated save can roll back a secondary that is ahead.
pub(crate) fn save_snapshot(
    shard: &str,
    session: &str,
    runtime: &Runtime,
    master: Option<u64>,
) -> model::Result<u64> {
    if runtime.session_id != session {
        return Err(Error::new(
            ErrorCode::StaleReference,
            format!("world session changed on {shard} before save"),
        ));
    }
    let snapshot = runtime.snapshot;
    if master.is_none() && !valid_save_target(snapshot) {
        return Err(Error::new(
            ErrorCode::Protocol,
            format!("invalid save snapshot ID {snapshot} on {shard}"),
        ));
    }
    if let Some(target) = master
        && snapshot > target
    {
        return Err(Error::new(
            ErrorCode::Conflict,
            "a secondary snapshot is ahead of the master; saving could roll it backward",
        )
        .with_details(serde_json::json!({
            "shard":shard,"snapshot_id":snapshot,"master_snapshot_id":target
        })));
    }
    Ok(snapshot)
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SnapshotPage {
    pub session_id: String,
    pub snapshots: Vec<Snapshot>,
    pub has_more: bool,
}

impl SnapshotPage {
    pub(crate) fn parse(
        shard: &str,
        reply: Value,
        limit: u64,
        mut before: Option<u64>,
    ) -> model::Result<Self> {
        let invalid = || Error::new(ErrorCode::Protocol, "invalid native snapshot catalog");
        if !reply.is_object() {
            return Err(invalid());
        }
        let page: Self = serde_json::from_value(reply).map_err(|_| invalid())?;
        if page.snapshots.len() as u64 > limit || (page.has_more && page.snapshots.is_empty()) {
            return Err(invalid());
        }
        for snapshot in &page.snapshots {
            if snapshot.snapshot_id > MAX_SAFE_INTEGER
                || before.is_some_and(|id| snapshot.snapshot_id >= id)
            {
                return Err(Error::new(
                    ErrorCode::Protocol,
                    "invalid native snapshot identifier",
                ));
            }
            before = Some(snapshot.snapshot_id);
            if let Some(file) = &snapshot.world_file
                && !snapshot_file(shard, &page.session_id, file)
                    .is_ok_and(|(id, _)| id == snapshot.snapshot_id)
            {
                return Err(Error::new(
                    ErrorCode::Protocol,
                    "native snapshot path does not match its session and ID",
                ));
            }
        }
        Ok(page)
    }
}

pub(crate) fn is_snapshot_name(name: &str) -> bool {
    name.len() == 10 && name.bytes().all(|byte| byte.is_ascii_digit())
}

pub(crate) fn checked_snapshot_id(name: &str) -> Result<Option<u64>> {
    if !is_snapshot_name(name) {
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

pub(crate) fn parse_shardindex_session(bytes: &[u8]) -> Result<Option<String>> {
    let text = std::str::from_utf8(bytes).context("shardindex is not UTF-8")?;
    checked_session(crate::lua::shard_session_id(text)?)
}

pub(crate) fn read_indexed_session(room: &RoomReader, shard: &str) -> Result<Option<String>> {
    let index = Path::new(shard).join("save/shardindex");
    let read = || -> Result<Option<String>> {
        let Some(bytes) = room.read_optional_bytes(&index)? else {
            return Ok(None);
        };
        parse_shardindex_session(&bytes)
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
    ) -> Result<Option<u64>> {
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
            return Ok(Some(head));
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
        Ok(None)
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

#[test]
fn snapshot_page_checks_the_exclusive_cursor_and_limit_including_player_only_entries() {
    let page = serde_json::json!({
        "session_id":"SESSION",
        "snapshots":[
            {"snapshot_id":5, "world_file":null},
            {"snapshot_id":2, "world_file":"session/SESSION/0000000002"}
        ],
        "has_more":true
    });
    for (limit, before) in [(1, None), (2, Some(5)), (2, Some(4))] {
        let error = SnapshotPage::parse("Master", page.clone(), limit, before)
            .err()
            .unwrap();
        assert_eq!(error.code, ErrorCode::Protocol);
    }
    let page = SnapshotPage::parse("Master", page, 2, Some(6)).unwrap();
    assert!(page.snapshots[0].world_file.is_none());
    assert_eq!(page.snapshots[1].snapshot_id, 2);
}

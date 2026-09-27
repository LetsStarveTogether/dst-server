//! Native load evidence and the single automatic rollback for a room.

mod evidence;
mod failure;
mod legacy;
mod progress;

pub use evidence::RecordedLoad;
#[cfg(test)]
use failure::classify;
pub(crate) use failure::verified_load_failure;
pub use failure::{
    ClosedReason, ControlFailure, ControlFailureReason, FailedLoad, Failure, FailureCause,
    FailureRecord, FailureStage, FailureTrigger, FailureTriggerKind, RecoveryErrorReason,
    ShardCause, ShardFailure,
};
pub use legacy::Legacy as LegacyRecovery;
pub(crate) use legacy::{legacy_status, upgrade};
use progress::Progress;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    files::{RoomLock, RoomReader},
    model::{Error, ErrorCode},
};

pub const MAX_SNAPSHOT_GAP: u64 = 3;
pub const STABLE_RESET: Duration = Duration::from_secs(30 * 60);

/// Entries must come from the native catalog with validated world file paths.
#[derive(Clone, Debug, Serialize)]
pub struct Snapshot {
    pub snapshot_id: u64,
    pub world_file: Option<String>,
}

crate::validation::object! {
    @deserialize
    struct Snapshot {
        snapshot_id: u64,
        #[serde(deserialize_with = "Option::deserialize")]
        world_file: Option<String>,
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Catalog {
    pub session_id: String,
    pub latest_world_file: String,
    pub snapshots: Vec<Snapshot>,
}

pub type Catalogs = BTreeMap<String, Catalog>;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SavedShard {
    pub session_id: String,
    pub snapshot_id: u64,
    pub world_file: String,
}

pub type SavedRoom = BTreeMap<String, SavedShard>;

pub(crate) fn nonempty_world_file(room: &RoomReader, path: &Path) -> bool {
    room.open_regular(path)
        .is_ok_and(|file| file.metadata().is_ok_and(|metadata| metadata.len() > 0))
}

fn require_session(room: &RoomReader, shard: &str, session: &str) -> Result<()> {
    ensure!(
        crate::saves::read_indexed_session(room, shard)?.as_deref() == Some(session),
        "{} selects a different session than the recorded world",
        room.directory()
            .join(shard)
            .join("save/shardindex")
            .display()
    );
    Ok(())
}

pub(crate) fn require_target_file(
    root: &Path,
    shard: &str,
    session: &str,
    file: &str,
    nonempty: impl FnOnce(&Path) -> bool,
) -> Result<u64> {
    let (id, path) = crate::saves::snapshot_file(shard, session, file).map_err(|error| {
        Error::new(ErrorCode::Protocol, error.to_string())
            .recovery(shard, RecoveryErrorReason::InvalidPath)
            .requiring_repair()
    })?;
    ensure!(
        nonempty(&path),
        Error::new(
            ErrorCode::Protocol,
            format!(
                "world file is missing, unreadable or empty: {}",
                root.join(&path).display()
            )
        )
        .recovery(shard, RecoveryErrorReason::MissingWorldFile)
        .requiring_repair()
    );
    Ok(id)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShardPlan {
    pub original: SavedShard,
    pub target: SavedShard,
    pub before: String,
    pub after: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FixedTarget {
    pub snapshot_id: u64,
    pub shards: BTreeMap<String, ShardPlan>,
}

pub type FailedFiles = BTreeMap<String, RecordedLoad>;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub enum RecoveryState {
    Clear {},
    Observed {
        files: FailedFiles,
    },
    Confirmed {
        files: FailedFiles,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rollback_before: Option<u64>,
    },
    Pinned {
        target: FixedTarget,
    },
    Used {
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        shards: BTreeSet<String>,
    },
}

impl Default for RecoveryState {
    fn default() -> Self {
        Self::Clear {}
    }
}

pub(super) fn valid_text(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn verify_saved(saved: &SavedShard) -> Result<()> {
    ensure!(
        valid_text(&saved.session_id, 128),
        "invalid session identity"
    );
    ensure!(
        saved.snapshot_id > 0 && saved.snapshot_id <= crate::model::MAX_SAFE_INTEGER,
        "invalid snapshot identity"
    );
    ensure!(
        valid_text(&saved.world_file, 4096),
        "invalid native snapshot path"
    );
    Ok(())
}

pub fn load(room: &RoomReader) -> Result<RecoveryState> {
    decode(&room.read_state()?).with_context(|| {
        format!(
            "read {} recovery",
            room.directory().join(".dst-server.json").display()
        )
    })
}

pub(crate) fn decode(
    document: &serde_json::Map<String, serde_json::Value>,
) -> Result<RecoveryState> {
    let Some(value) = document.get("recovery") else {
        return Ok(RecoveryState::default());
    };
    let state = if value.get("phase").is_some() {
        crate::files::state_section(document, "recovery")?
    } else {
        legacy::decode(value)?
    };
    state.validate()?;
    Ok(state)
}

impl RecoveryState {
    pub(crate) fn validate(&self) -> Result<()> {
        match self {
            RecoveryState::Observed { files } | RecoveryState::Confirmed { files, .. } => {
                ensure!(!files.is_empty(), "no failed world in recovery evidence");
                let mut ids = BTreeSet::new();
                for (shard, record) in files {
                    crate::configuration::validate_configured_shard_name(shard)?;
                    ids.insert(record.file.snapshot(shard)?.0);
                    ensure!(
                        record.sha256.as_deref().is_none_or(valid_digest),
                        "invalid failed world fingerprint on {shard}"
                    );
                }
                if let RecoveryState::Confirmed {
                    rollback_before: Some(id),
                    ..
                } = self
                {
                    ensure!(
                        ids.contains(id),
                        "rollback bound does not match a recorded failure"
                    );
                }
            }
            RecoveryState::Pinned { target } => target.validate()?,
            RecoveryState::Used { shards } => {
                for name in shards {
                    crate::configuration::validate_configured_shard_name(name)?;
                }
            }
            RecoveryState::Clear {} => {}
        }
        Ok(())
    }

    fn failed_files(&self) -> Option<&FailedFiles> {
        match self {
            Self::Observed { files } | Self::Confirmed { files, .. } => Some(files),
            _ => None,
        }
    }

    pub(crate) fn check_source<'a>(
        &self,
        room: &RoomReader,
        shards: impl Iterator<Item = &'a str>,
        nonempty: impl Fn(&Path) -> bool,
    ) -> Result<()> {
        let configured: BTreeSet<_> = shards.collect();
        match self {
            Self::Observed { files } | Self::Confirmed { files, .. } => {
                for (name, record) in files {
                    // A retired shard may keep its saves outside the active topology.
                    if !configured.contains(name.as_str()) {
                        record.file.current_file(room, name)?;
                    }
                }
            }
            Self::Pinned { target } => {
                ensure!(
                    target
                        .shards
                        .keys()
                        .map(String::as_str)
                        .eq(configured.iter().copied()),
                    Error::configuration(
                        "recovery",
                        format!(
                            "persisted recovery target in {} differs from native shard topology (recorded {:?}, configured {configured:?})",
                            room.directory().join(crate::files::STATE_FILE).display(),
                            target.shards.keys()
                        )
                    )
                );
                for (name, plan) in &target.shards {
                    let saved = &plan.target;
                    require_target_file(
                        room.directory(),
                        name,
                        &saved.session_id,
                        &saved.world_file,
                        &nonempty,
                    )?;
                }
            }
            Self::Used { .. } | Self::Clear {} => {}
        }
        Ok(())
    }

    pub(crate) fn world_evidence(&self, shard: &str) -> Result<Option<(&str, Option<u64>)>> {
        if let Some(record) = self.failed_files().and_then(|files| files.get(shard)) {
            let (id, _) = record.file.snapshot(shard)?;
            return Ok(Some((&record.file.session_id, Some(id))));
        }
        if let Self::Pinned { target } = self
            && let Some(plan) = target.shards.get(shard)
        {
            return Ok(Some((&plan.original.session_id, None)));
        }
        Ok(None)
    }

    fn write_to(&self, document: &mut serde_json::Map<String, serde_json::Value>) -> Result<()> {
        if matches!(self, Self::Clear {}) {
            document.remove("recovery");
        } else {
            document.insert("recovery".into(), serde_json::to_value(self)?);
        }
        Ok(())
    }

    fn save(&self, room: &mut RoomLock) -> Result<()> {
        room.update_state(|document| self.write_to(document))
            .with_context(|| {
                format!(
                    "write {} recovery",
                    room.directory().join(crate::files::STATE_FILE).display()
                )
            })
    }

    pub(crate) fn pending(&self) -> bool {
        matches!(self, Self::Confirmed { .. } | Self::Pinned { .. })
    }
}

#[derive(Default)]
pub(crate) enum FailureObservation {
    #[default]
    New,
    Pending(RecoveryState),
    Persisted,
}

impl FailureObservation {
    pub(crate) fn persist(&mut self, room: &mut RoomLock, failure: &Failure) -> Result<()> {
        if matches!(self, Self::Persisted) {
            return Ok(());
        }
        let previous = load(room)?;
        if matches!(
            previous,
            RecoveryState::Used { .. } | RecoveryState::Pinned { .. }
        ) {
            *self = Self::Persisted;
            return Ok(());
        }
        if matches!(self, Self::New) {
            let next = match failure {
                Failure::LoadFailure { shards } if !shards.is_empty() => {
                    evidence::record(room, shards, previous.failed_files())?
                }
                _ => RecoveryState::Clear {},
            };
            if next != previous {
                *self = Self::Pending(next);
            }
        }
        if let Self::Pending(next) = self {
            if *next == previous {
                // The rename succeeded, but syncing its directory failed.
                room.sync_directory()?;
            } else {
                next.save(room)?;
            }
        }
        *self = Self::Persisted;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn observe_failure(room: &mut RoomLock, failure: &Failure) -> Result<()> {
    FailureObservation::default().persist(room, failure)
}

pub(crate) fn for_start(room: &mut RoomLock) -> Result<RecoveryState> {
    let state = load(room)?;
    if let Some(files) = state.failed_files()
        && !evidence::still_current(room, files)?
    {
        let clear = RecoveryState::Clear {};
        clear.save(room)?;
        return Ok(clear);
    }
    Ok(state)
}

pub(crate) fn live_start(room: &mut RoomLock) -> Result<()> {
    ensure!(
        !for_start(room)?.pending(),
        "finish the pending save recovery before starting the room"
    );
    Ok(())
}

pub(crate) fn clear_failed_loads(room: &mut RoomLock) -> Result<()> {
    if matches!(load(room)?, RecoveryState::Observed { .. }) {
        RecoveryState::Clear {}.save(room)?;
    }
    Ok(())
}

pub(crate) fn mark_prepared(room: &mut RoomLock, expected: &FixedTarget) -> Result<()> {
    ensure!(
        matches!(load(room)?, RecoveryState::Pinned { target } if target == *expected),
        "persisted rollback target changed during recovery"
    );
    RecoveryState::Used {
        shards: expected.shards.keys().cloned().collect(),
    }
    .save(room)
}

pub(crate) fn reset_after_stable(room: &mut RoomLock, continuous: Duration) -> Result<()> {
    if continuous >= STABLE_RESET && matches!(load(room)?, RecoveryState::Used { .. }) {
        RecoveryState::Clear {}.save(room)?;
    }
    Ok(())
}

impl FixedTarget {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.shards
                .values()
                .any(|shard| shard.original.snapshot_id > self.snapshot_id),
            "pinned rollback does not precede a failed world"
        );
        for (name, shard) in &self.shards {
            crate::configuration::validate_configured_shard_name(name)?;
            for file in [&shard.original, &shard.target] {
                verify_saved(file)?;
                let (id, _) =
                    crate::saves::snapshot_file(name, &file.session_id, &file.world_file)?;
                ensure!(
                    id == file.snapshot_id,
                    "world file and snapshot number disagree on {name}"
                );
            }
            ensure!(
                shard.target.session_id == shard.original.session_id
                    && shard.target.snapshot_id == self.snapshot_id
                    && shard
                        .original
                        .snapshot_id
                        .checked_sub(self.snapshot_id)
                        .is_some_and(|gap| gap <= MAX_SNAPSHOT_GAP),
                "invalid rollback range on {name}"
            );
            for digest in [&shard.before, &shard.after] {
                ensure!(
                    valid_digest(digest),
                    "invalid rollback fingerprint on {name}"
                );
            }
        }
        Ok(())
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|ch| ch.is_ascii_hexdigit())
}

pub(crate) fn select_target(
    room: &mut RoomLock,
    required: &BTreeSet<String>,
    catalogs: &Catalogs,
) -> Result<Option<FixedTarget>> {
    let (files, failed) = match for_start(room)? {
        RecoveryState::Confirmed {
            files,
            rollback_before,
        } => (
            files,
            rollback_before
                .context("confirmed recovery is missing its repeated snapshot number")?,
        ),
        RecoveryState::Clear {} => return Ok(None),
        _ => anyhow::bail!("automatic rollback requires repeated native load evidence"),
    };
    let latest = latest_room(required, catalogs)?;
    let snapshot_id = previous_target(&latest, catalogs, failed)
        .context("no earlier complete snapshot shared by all shards")?;
    for (name, record) in files {
        let current = latest.get(&name).context("failed shard is missing")?;
        let (failed_id, path) = record.file.snapshot(&name)?;
        ensure!(
            record.file.session_id == current.session_id && failed_id == current.snapshot_id,
            "native world changed on {name}"
        );
        ensure!(
            failed_id != snapshot_id,
            "selected rollback target already failed to decode: {}",
            room.directory().join(path).display()
        );
    }
    let mut shards = BTreeMap::new();
    for (name, original) in latest {
        let catalog = &catalogs[&name];
        let snapshot = catalog
            .snapshots
            .iter()
            .find(|s| s.snapshot_id == snapshot_id)
            .unwrap();
        let target = saved(catalog, snapshot)?;
        let progress = Progress::read(room, &name, &original.session_id, snapshot_id)?;
        ensure!(
            progress.world == original.snapshot_id,
            "native and on-disk world progress disagree on {name}"
        );
        ensure!(
            progress.highest - snapshot_id <= MAX_SNAPSHOT_GAP,
            "rollback from {} to {snapshot_id} exceeds the {MAX_SNAPSHOT_GAP}-snapshot limit on {name}",
            progress.highest
        );
        shards.insert(
            name,
            ShardPlan {
                original,
                target,
                before: progress.before,
                after: progress.after,
            },
        );
    }
    let target = FixedTarget {
        snapshot_id,
        shards,
    };
    target.validate()?;
    RecoveryState::Pinned {
        target: target.clone(),
    }
    .save(room)?;
    Ok(Some(target))
}

pub(crate) fn replay_shards(
    room: &RoomReader,
    target: &FixedTarget,
    catalogs: &Catalogs,
) -> Result<BTreeSet<String>> {
    let latest = latest_room(&target.shards.keys().cloned().collect(), catalogs)?;
    let mut pending = BTreeSet::new();
    for (name, current) in latest {
        let shard = &target.shards[&name];
        ensure!(
            current.session_id == shard.original.session_id,
            "session changed on {name}"
        );
        let disk = Progress::read(room, &name, &current.session_id, target.snapshot_id)?;
        ensure!(
            disk.world == current.snapshot_id,
            "native and on-disk world progress disagree on {name}"
        );
        if current.snapshot_id == shard.target.snapshot_id && disk.before == shard.after {
            continue;
        }
        ensure!(
            current.snapshot_id == shard.original.snapshot_id && disk.before == shard.before,
            "world or player progress on {name} differs from the recorded rollback"
        );
        pending.insert(name);
    }
    Ok(pending)
}

pub(crate) fn verify_applied(room: &RoomReader, name: &str, shard: &ShardPlan) -> Result<()> {
    let saved = &shard.target;
    let disk = Progress::read(room, name, &saved.session_id, saved.snapshot_id)?;
    ensure!(
        disk.world == saved.snapshot_id && disk.before == shard.after,
        "world or player progress on {name} differs from the expected rollback result"
    );
    Ok(())
}

fn saved(catalog: &Catalog, snapshot: &Snapshot) -> Result<SavedShard> {
    let saved = SavedShard {
        session_id: catalog.session_id.clone(),
        snapshot_id: snapshot.snapshot_id,
        world_file: snapshot
            .world_file
            .clone()
            .context("snapshot world file is missing")?,
    };
    verify_saved(&saved)?;
    Ok(saved)
}

fn latest_room(required: &BTreeSet<String>, catalogs: &Catalogs) -> Result<SavedRoom> {
    ensure!(
        !required.is_empty() && catalogs.keys().eq(required.iter()),
        "required shard catalogs differ"
    );
    required
        .iter()
        .map(|name| {
            let catalog = &catalogs[name];
            let (latest_id, _) =
                crate::saves::snapshot_file(name, &catalog.session_id, &catalog.latest_world_file)?;
            Ok((
                name.clone(),
                SavedShard {
                    session_id: catalog.session_id.clone(),
                    snapshot_id: latest_id,
                    world_file: catalog.latest_world_file.clone(),
                },
            ))
        })
        .collect()
}

fn previous_target(
    latest: &SavedRoom,
    catalogs: &Catalogs,
    failed_snapshot_id: u64,
) -> Option<u64> {
    let oldest = latest
        .values()
        .map(|saved| saved.snapshot_id)
        .min()
        .unwrap();
    let first = catalogs.values().next().unwrap();
    first
        .snapshots
        .iter()
        .filter(|snapshot| {
            snapshot.snapshot_id > 0
                && snapshot.snapshot_id < failed_snapshot_id
                && snapshot.snapshot_id <= oldest
        })
        .filter(|snapshot| {
            catalogs.values().all(|catalog| {
                catalog.snapshots.iter().any(|other| {
                    other.snapshot_id == snapshot.snapshot_id && other.world_file.is_some()
                })
            })
        })
        .map(|snapshot| snapshot.snapshot_id)
        .max()
}

#[cfg(test)]
mod tests;

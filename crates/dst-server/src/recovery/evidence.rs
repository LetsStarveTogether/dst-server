use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::{FailedFiles, FailedLoad, RecoveryState, progress, require_session};
use crate::{files::RoomReader, saves};

/// A native decode failure measured after the processes have stopped writing.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedLoad {
    #[serde(flatten)]
    pub(super) file: FailedLoad,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sha256: Option<String>,
}

impl FailedLoad {
    pub(super) fn snapshot(&self, shard: &str) -> Result<(u64, PathBuf)> {
        saves::snapshot_file(shard, &self.session_id, &self.world_file)
    }

    pub(super) fn same_world(&self, shard: &str, other: &Self) -> Result<bool> {
        Ok(
            self.session_id == other.session_id
                && self.snapshot(shard)? == other.snapshot(shard)?,
        )
    }

    /// A newer world supersedes this failure. Going backwards needs an operator.
    pub(super) fn current_file(&self, room: &RoomReader, shard: &str) -> Result<Option<PathBuf>> {
        let (id, path) = self.snapshot(shard)?;
        require_session(room, shard, &self.session_id)?;
        let latest = saves::latest_world(room, path.parent().expect("validated snapshot path"))?;
        Ok(saves::still_latest(&room.directory().join(&path), id, latest)?.then_some(path))
    }
}

impl RecordedLoad {
    fn still_current(&self, room: &RoomReader, shard: &str) -> Result<bool> {
        let path = self.file.current_file(room, shard)?;
        if let (Some(path), Some(expected)) = (path, &self.sha256) {
            return Ok(progress::world_digest(room, &path)? == *expected);
        }
        Ok(false)
    }
}

pub(super) fn still_current(room: &RoomReader, files: &FailedFiles) -> Result<bool> {
    let mut current = true;
    // A replacement on one shard must not hide missing progress on another.
    for (shard, record) in files {
        current &= record.still_current(room, shard)?;
    }
    Ok(current)
}

pub(super) fn record(
    room: &RoomReader,
    failures: &BTreeMap<String, FailedLoad>,
    previous: Option<&FailedFiles>,
) -> Result<RecoveryState> {
    let mut observed = FailedFiles::new();
    for (shard, file) in failures {
        if let Some(path) = file.current_file(room, shard)? {
            observed.insert(
                shard.clone(),
                RecordedLoad {
                    file: file.clone(),
                    sha256: Some(progress::world_digest(room, &path)?),
                },
            );
        }
    }
    if let Some(previous) = previous {
        let mut current = true;
        let mut rollback_before: Option<u64> = None;
        for (shard, old) in previous {
            if let Some(new) = observed.get(shard)
                && old.file.same_world(shard, &new.file)?
            {
                let matched = old.sha256 == new.sha256;
                current &= matched;
                if matched {
                    let (id, _) = new.file.snapshot(shard)?;
                    rollback_before = Some(rollback_before.map_or(id, |other| other.min(id)));
                }
            } else {
                current &= old.still_current(room, shard)?;
            }
        }
        if current && observed.len() == failures.len() && rollback_before.is_some() {
            // Every witnessed file protects current progress. Only repeated failures choose the bound.
            for (shard, old) in previous {
                observed.entry(shard.clone()).or_insert_with(|| old.clone());
            }
            return Ok(RecoveryState::Confirmed {
                files: observed,
                rollback_before,
            });
        }
    }
    if observed.len() != failures.len() {
        return Ok(RecoveryState::Clear {});
    }
    Ok(RecoveryState::Observed { files: observed })
}

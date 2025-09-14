//! Persist recovery decisions before restarting a game or changing native snapshots.

use crate::files::RoomLock;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

pub const CURRENT_RESTARTS: u8 = 2;

pub const RETRY_DELAY: Duration = Duration::from_secs(30);

pub const STABLE_RESET: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Clock {
    pub cycles: u64,
    pub segs: Segments,
    pub phase: Phase,
    pub totaltimeinphase: f64,
    pub remainingtimeinphase: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Segments {
    pub day: u8,
    pub dusk: u8,
    pub night: u8,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Day,
    Dusk,
    Night,
}

/// Entries must come from the native catalog; a missing/unreadable .meta remains None.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub snapshot_id: u64,
    pub world_file: Option<String>,
    pub clock: Option<Clock>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Catalog {
    pub session_id: String,
    pub latest_world_file: String,
    pub snapshots: Vec<Snapshot>,
}

pub type Catalogs = BTreeMap<String, Catalog>;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SavedShard {
    pub session_id: String,
    pub snapshot_id: u64,
    pub world_file: String,
    pub clock: Clock,
}

pub type SavedRoom = BTreeMap<String, SavedShard>;

/// Only construct LoadFailure after identifying the native loader's failed file
/// and excluding disk, permission, configuration and Mod failures.
#[derive(Clone, Debug)]
pub enum Failure {
    Retryable,
    LoadFailure {
        shard: String,
        session_id: String,
        world_file: String,
    },
    Disk,
    Permission,
    Configuration,
    Mods,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosedReason {
    Disk,
    Permission,
    Configuration,
    Mods,
    UnknownFailure,
    UnprovenSnapshots,
    SessionChanged,
    LatestSnapshotsDiffer,
    CurrentSaveChanged,
    UnprovenLoadFailure,
    CurrentRetriesExhausted,
    RollbackAlreadyUsed,
    NoPreviousCompleteSnapshot,
    UnprovenRollbackTime,
    RecoveryTargetFailed,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetPhase {
    Preparing,
    Starting,
    Ready,
    Failed,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FixedTarget {
    pub snapshot_id: u64,
    pub shards: SavedRoom,
    pub applied: BTreeSet<String>,
    pub phase: TargetPhase,
    /// Current-save retries would have let native shard synchronization discard progress.
    pub skipped_current_retries: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CurrentRetry {
    pub not_before_ms: u64,
    pub started: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryState {
    pub version: u8,
    pub restarts_used: u8,
    pub last_open_window_ms: Option<u64>,
    pub closed: Option<ClosedReason>,
    pub latest: Option<SavedRoom>,
    pub retry: Option<CurrentRetry>,
    pub target: Option<FixedTarget>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Decision {
    RetryCurrent {
        attempt: u8,
        not_before_ms: u64,
        shards: SavedRoom,
    },
    Restore {
        target: FixedTarget,
        resumed: bool,
    },
    StayClosed {
        reason: ClosedReason,
    },
}

pub fn load(room: &RoomLock) -> Result<RecoveryState> {
    todo!()
}

/// Call only after all game processes have stopped and catalogs are read afresh.
/// Returning a retry/restore proves the decision was persisted before native mutation.
pub fn on_failure(
    room: &mut RoomLock,
    failure: Failure,
    required: &BTreeSet<String>,
    catalogs: &Catalogs,
    now_ms: u64,
) -> Result<Decision> {
    todo!()
}

/// Resume the saved target; an interrupted current-save start consumes its existing slot.
/// If that start had already begun, reserve the next available retry rather than repeating it indefinitely.
pub fn resume_pending(
    room: &mut RoomLock,
    required: &BTreeSet<String>,
    catalogs: &Catalogs,
    now_ms: u64,
) -> Result<Option<Decision>> {
    todo!()
}

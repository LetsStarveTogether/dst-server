//! Native load evidence and the single automatic rollback for a room.

mod evidence;
mod legacy;
mod progress;

pub use evidence::RecordedLoad;
pub(crate) use legacy::{legacy_status, upgrade};
use progress::Progress;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    driver::{DriverErrorCode, DriverState},
    files::{RoomLock, RoomReader},
    model::{Error, ErrorCode, SessionIdentity},
    process::{ExitSummary, NativeDiagnostics},
};

pub const MAX_SNAPSHOT_GAP: u64 = 3;
pub const STABLE_RESET: Duration = Duration::from_secs(30 * 60);

/// Entries must come from the native catalog with validated world file paths.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub snapshot_id: u64,
    pub world_file: Option<String>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailedLoad {
    pub session_id: String,
    pub world_file: String,
}

/// Only construct LoadFailure after identifying the native loader's failed file
/// and excluding disk, permission, configuration and Mod failures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Failure {
    Retryable,
    LoadFailure {
        shards: BTreeMap<String, FailedLoad>,
    },
    Disk,
    Permission,
    Configuration,
    Mods,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureStage {
    Prepare,
    Startup,
    Runtime,
    Shutdown,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureTriggerKind {
    Operation,
    ProcessExited,
    ForcedStop,
    AgentInterrupted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailureTrigger {
    pub kind: FailureTriggerKind,
    pub stage: FailureStage,
    pub code: Option<ErrorCode>,
    pub command: Option<String>,
    pub operation_id: Option<String>,
    pub observed_at_ms: u64,
    pub force_requested: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShardCause {
    LoginTransport,
    Runtime { identity: SessionIdentity },
    LoadFailure { file: FailedLoad },
    Unknown,
}

pub use crate::driver::ControlFailureReason;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlFailure {
    pub code: DriverErrorCode,
    pub reason: ControlFailureReason,
}

fn control_failure(state: &DriverState) -> Option<ControlFailure> {
    let error = state.failure.as_ref()?;
    Some(ControlFailure {
        code: error.code,
        reason: error.reason.unwrap_or(match error.code {
            DriverErrorCode::Transport => ControlFailureReason::Transport,
            _ => ControlFailureReason::InvalidFrame,
        }),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardFailure {
    pub process_id: Option<String>,
    pub nonce: Option<String>,
    pub generation: Option<u64>,
    /// Included in the fault scope or observed to fail independently of cleanup.
    pub failed: bool,
    pub cause: ShardCause,
    /// Cleanup may invalidate the original evidence, but cannot create new permission.
    pub evidence_current: bool,
    pub native_diagnostics: NativeDiagnostics,
    pub control_error: Option<ControlFailure>,
    pub exit: Option<ExitSummary>,
}

impl ShardFailure {
    fn capture(state: Option<&DriverState>, failed: bool) -> Self {
        Self {
            process_id: state.map(|state| state.process_id.clone()),
            nonce: state.map(|state| state.nonce.clone()),
            generation: state.and_then(|state| state.generation),
            failed,
            cause: state.map_or(ShardCause::Unknown, shard_cause),
            evidence_current: true,
            native_diagnostics: state
                .map(|state| state.native_diagnostics.clone())
                .unwrap_or_default(),
            control_error: state.and_then(control_failure),
            exit: state.and_then(|state| state.exit.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCause {
    LoginTransport,
    LuaError,
    RuntimeFailure,
    LoadFailure,
    OperationFailure,
    AgentInterrupted,
    Mixed,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryErrorReason {
    MissingSession,
    SessionChanged,
    WorldAlreadyLoaded,
    InvalidCatalog,
    TargetNotFound,
    TargetPathMismatch,
    CurrentNotFound,
    CurrentSaveChanged,
    TargetIsNewer,
    TargetNotSelected,
    NativeRecoveryFailed,
    MissingLatest,
    InvalidPath,
    MissingWorldFile,
    UncleanExit,
    InvalidEvidence,
    Deadline,
    Cancelled,
    Unavailable,
}

impl RecoveryErrorReason {
    pub(crate) fn requires_repair(self) -> bool {
        matches!(
            self,
            Self::MissingSession
                | Self::InvalidCatalog
                | Self::SessionChanged
                | Self::CurrentSaveChanged
                | Self::MissingLatest
                | Self::MissingWorldFile
                | Self::TargetNotFound
                | Self::TargetPathMismatch
                | Self::TargetIsNewer
                | Self::CurrentNotFound
                | Self::InvalidPath
                | Self::TargetNotSelected
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailureRecord {
    pub attempt_id: String,
    pub cause: FailureCause,
    pub trigger: FailureTrigger,
    pub shards: BTreeMap<String, ShardFailure>,
    pub complete: bool,
    pub classification: Failure,
}

impl FailureRecord {
    pub(crate) fn merge_observed(&mut self, states: &BTreeMap<String, DriverState>) {
        for (name, shard) in &mut self.shards {
            let source = states.get(name);
            // A sibling can still be loading its first world when another shard fails.
            if self.trigger.stage == FailureStage::Startup
                && !shard.failed
                && matches!(shard.cause, ShardCause::Unknown)
                && let Some(state) = source
                && shard.process_id.as_ref() == Some(&state.process_id)
                && shard.nonce.as_ref() == Some(&state.nonce)
                && let Some(file) = verified_load_failure(state)
            {
                shard.cause = ShardCause::LoadFailure { file };
                shard.generation = state.generation;
                shard.evidence_current = true;
            }
            shard.failed |= source.is_some_and(|state| {
                independently_failed(state)
                    || matches!(&shard.cause, ShardCause::Runtime { identity }
                    if state.generation != Some(identity.generation))
            });
            if let Some(source) = source.filter(|source| {
                shard.process_id.as_ref() == Some(&source.process_id)
                    && shard.nonce.as_ref() == Some(&source.nonce)
            }) {
                shard.evidence_current &= match &shard.cause {
                    ShardCause::LoginTransport => source.login_retry_permitted(),
                    ShardCause::Runtime { identity } => {
                        source.generation == Some(identity.generation)
                            && source.native_ready
                            && source.runtime.as_ref().is_some_and(|runtime| {
                                runtime["session_id"].as_str() == Some(&identity.session_id)
                            })
                    }
                    ShardCause::LoadFailure { file } => {
                        source.generation == shard.generation
                            && verified_load_failure(source).is_some_and(|latest| {
                                file.same_world(name, &latest).unwrap_or(false)
                            })
                    }
                    ShardCause::Unknown => false,
                };
                shard.exit = source.exit.clone();
                shard.control_error = shard
                    .control_error
                    .take()
                    .or_else(|| control_failure(source));
                shard.native_diagnostics = source.native_diagnostics.clone();
            } else {
                shard.exit = None;
                shard.evidence_current = false;
            }
        }
    }

    fn describe_cause(&mut self) {
        let mut causes =
            self.shards
                .values()
                .filter(|shard| shard.failed)
                .map(|shard| match &shard.cause {
                    ShardCause::LoginTransport => FailureCause::LoginTransport,
                    ShardCause::LoadFailure { .. } => FailureCause::LoadFailure,
                    ShardCause::Runtime { .. } if self.trigger.code == Some(ErrorCode::Lua) => {
                        FailureCause::LuaError
                    }
                    ShardCause::Runtime { .. } => FailureCause::RuntimeFailure,
                    ShardCause::Unknown => FailureCause::OperationFailure,
                });
        let first = causes.next().unwrap_or(FailureCause::OperationFailure);
        self.cause = if causes.all(|cause| cause == first) {
            first
        } else {
            FailureCause::Mixed
        };
    }
}

fn independently_failed(state: &DriverState) -> bool {
    state.failure.is_some()
        || state.load_failure.is_some()
        || state.login_retry_permitted()
        || !state.stopping && !state.running && !state.exit.as_ref().is_some_and(|exit| exit.forced)
        || state
            .exit
            .as_ref()
            .is_some_and(|exit| !exit.forced && exit.returncode.is_some_and(|code| code != 0))
}

fn shard_cause(state: &DriverState) -> ShardCause {
    if state.load_failure.is_some() {
        return verified_load_failure(state)
            .map_or(ShardCause::Unknown, |file| ShardCause::LoadFailure { file });
    }
    if state.login_retry_permitted() {
        return ShardCause::LoginTransport;
    }
    if state.native_ready
        && let Some(runtime) = &state.runtime
        && let Some(generation) = state.generation
        && let Some(session) = state
            .session_id
            .as_ref()
            .filter(|session| valid_text(session, 128))
        && runtime["session_id"].as_str() == Some(session)
    {
        return ShardCause::Runtime {
            identity: SessionIdentity {
                session_id: session.clone(),
                process_id: state.process_id.clone(),
                generation,
            },
        };
    }
    ShardCause::Unknown
}

pub(crate) fn verified_load_failure(state: &DriverState) -> Option<FailedLoad> {
    let record = state.load_failure.as_ref()?;
    let session = record["session_id"]
        .as_str()
        .filter(|value| valid_text(value, 128))?;
    let file = record["world_file"].as_str()?;
    if record["event"] != "world_load_failed"
        || record["nonce"] != state.nonce
        || record["generation"].as_u64() != state.generation
        || state.generation.is_none()
        || record["phase"] != "decode"
        || record["read_succeeded"] != true
        || record["callback_entered"] != false
        || record["decoder_unchanged"] != true
        || !record["source_bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes > 0)
        || !matches!(
            record["reason"].as_str(),
            Some("parse_failed" | "decoded_nil" | "decoded_empty")
        )
        || crate::saves::snapshot_file(&state.shard, session, file).is_err()
    {
        return None;
    }
    Some(FailedLoad {
        session_id: session.into(),
        world_file: file.into(),
    })
}

/// Every actual failure must provide its own evidence after whole-room cleanup.
fn classify(shards: &BTreeMap<String, ShardFailure>, trigger: &FailureTrigger) -> Failure {
    if shards.is_empty()
        || shards.values().any(|shard| {
            shard.control_error.is_some()
                || shard
                    .exit
                    .as_ref()
                    .is_none_or(|exit| !exit.output_drained || exit.protocol_error.is_some())
        })
    {
        return Failure::Unknown;
    }
    let mut loads = BTreeMap::new();
    let mut retryable = false;
    for (name, shard) in shards.iter().filter(|(_, shard)| shard.failed) {
        if !shard.evidence_current {
            return Failure::Unknown;
        }
        match &shard.cause {
            ShardCause::LoadFailure { file } => {
                loads.insert(name.clone(), file.clone());
            }
            ShardCause::LoginTransport
                if trigger.stage == FailureStage::Startup
                    && matches!(
                        trigger.kind,
                        FailureTriggerKind::Operation | FailureTriggerKind::ProcessExited
                    ) =>
            {
                retryable = true
            }
            ShardCause::Runtime { .. } => retryable = true,
            ShardCause::LoginTransport => return Failure::Unknown,
            ShardCause::Unknown => return Failure::Unknown,
        }
    }
    if retryable {
        Failure::Retryable
    } else if !loads.is_empty() {
        Failure::LoadFailure { shards: loads }
    } else {
        Failure::Unknown
    }
}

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
) -> Result<()> {
    let (_, path) = crate::saves::snapshot_file(shard, session, file).map_err(|error| {
        Error::new(ErrorCode::Protocol, error.to_string())
            .with_details(serde_json::json!({
                "shard": shard, "reason": RecoveryErrorReason::InvalidPath,
            }))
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
        .with_details(
            serde_json::json!({"shard":shard, "reason":RecoveryErrorReason::MissingWorldFile})
        )
        .requiring_repair()
    );
    Ok(())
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
    SnapshotGapExceeded,
    CurrentSaveChanged,
    UnprovenLoadFailure,
    CurrentRetriesExhausted,
    RollbackAlreadyUsed,
    NoPreviousCompleteSnapshot,
    RecoveryTargetFailed,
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

fn valid_text(value: &str, limit: usize) -> bool {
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

impl FailureRecord {
    pub(crate) fn capture(
        attempt_id: String,
        trigger: FailureTrigger,
        required: &BTreeSet<String>,
        states: &BTreeMap<String, DriverState>,
        failed: &BTreeSet<String>,
    ) -> Self {
        let shards = required
            .iter()
            .map(|name| {
                let source = states.get(name);
                let failed = failed.contains(name) || source.is_some_and(independently_failed);
                (name.clone(), ShardFailure::capture(source, failed))
            })
            .collect();
        let mut record = FailureRecord {
            attempt_id,
            cause: FailureCause::OperationFailure,
            trigger,
            shards,
            complete: false,
            classification: Failure::Unknown,
        };
        record.describe_cause();
        record
    }

    pub(crate) fn finish(&mut self, states: &BTreeMap<String, DriverState>) {
        self.merge_observed(states);
        self.classification = classify(&self.shards, &self.trigger);
        self.complete = true;
    }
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
    match &state {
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
            } = &state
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
    Ok(state)
}

impl RecoveryState {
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

    fn save(&self, room: &mut RoomLock) -> Result<()> {
        room.update_state(|document| {
            document.insert("recovery".into(), serde_json::to_value(self)?);
            Ok(())
        })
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

pub(crate) fn observe_failure(room: &mut RoomLock, failure: &Failure) -> Result<()> {
    let previous = load(room)?;
    if matches!(
        previous,
        RecoveryState::Used { .. } | RecoveryState::Pinned { .. }
    ) {
        return Ok(());
    }
    let next = match failure {
        Failure::LoadFailure { shards } if !shards.is_empty() => {
            evidence::record(room, shards, previous.failed_files())?
        }
        _ => RecoveryState::Clear {},
    };
    if next != previous {
        next.save(room)?;
    }
    Ok(())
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

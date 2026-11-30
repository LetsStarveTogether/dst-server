//! Native load evidence and the single automatic rollback for a room.

mod legacy;
mod progress;

pub(crate) use legacy::{legacy_status, upgrade};
use progress::Progress;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    driver::{DriverErrorCode, DriverState},
    files::{RoomLock, RoomReader},
    lua,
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
                                latest.session_id == file.session_id
                                    && latest.world_file == file.world_file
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
        || native_path(&state.shard, session, file).is_err()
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

pub(crate) fn native_path(shard: &str, session: &str, file: &str) -> Result<PathBuf> {
    ensure!(
        valid_text(session, 128) && valid_text(file, 4096) && !file.contains('\\'),
        "invalid native world path"
    );
    let relative = file.strip_prefix("save/").unwrap_or(file);
    let parts: Vec<_> = relative.split('/').collect();
    ensure!(
        parts.len() == 3
            && parts[0] == "session"
            && parts[1] == session
            && crate::saves::snapshot_id(parts[2]).is_some()
            && parts
                .iter()
                .all(|part| !part.is_empty() && !matches!(*part, "." | "..")),
        "native world path does not belong to its session"
    );
    Ok(Path::new(shard).join("save").join(relative))
}

pub(crate) fn nonempty_world_file(room: &RoomReader, path: &Path) -> bool {
    room.open_regular(path)
        .is_ok_and(|file| file.metadata().is_ok_and(|metadata| metadata.len() > 0))
}

fn require_session(room: &RoomLock, shard: &str, session: &str) -> Result<()> {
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
    room: &RoomLock,
    shard: &str,
    session: &str,
    file: &str,
) -> Result<()> {
    let path = native_path(shard, session, file).map_err(|error| {
        Error::new(ErrorCode::Protocol, error.to_string())
            .with_details(serde_json::json!({
                "shard": shard, "reason": RecoveryErrorReason::InvalidPath,
            }))
            .requiring_repair()
    })?;
    ensure!(
        nonempty_world_file(room, &path),
        Error::new(
            ErrorCode::Protocol,
            format!(
                "world file is missing, unreadable or empty: {}",
                room.directory().join(&path).display()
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

pub type FailedFiles = BTreeMap<String, FailedLoad>;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub enum RecoveryState {
    Clear {},
    Observed { files: FailedFiles },
    Confirmed { files: FailedFiles },
    Pinned { target: FixedTarget },
    Used {},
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
        saved.snapshot_id > 0 && saved.snapshot_id <= lua::MAX_SAFE_INTEGER as u64,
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
        RecoveryState::Observed { files } | RecoveryState::Confirmed { files } => {
            ensure!(!files.is_empty(), "no failed world in recovery evidence");
            for (shard, file) in files {
                crate::configuration::validate_configured_shard_name(shard)?;
                native_path(shard, &file.session_id, &file.world_file)?;
            }
        }
        RecoveryState::Pinned { target } => target.validate()?,
        _ => {}
    }
    Ok(state)
}

impl RecoveryState {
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
        RecoveryState::Used {} | RecoveryState::Pinned { .. }
    ) {
        return Ok(());
    }
    let next = match failure {
        Failure::LoadFailure { shards } if !shards.is_empty() => {
            let repeated: FailedFiles = match &previous {
                RecoveryState::Observed { files } | RecoveryState::Confirmed { files } => shards
                    .iter()
                    .filter(|(name, file)| files.get(*name) == Some(file))
                    .map(|(name, file)| (name.clone(), file.clone()))
                    .collect(),
                _ => FailedFiles::new(),
            };
            if repeated.is_empty() {
                RecoveryState::Observed {
                    files: shards.clone(),
                }
            } else {
                RecoveryState::Confirmed { files: repeated }
            }
        }
        _ => RecoveryState::Clear {},
    };
    if next != previous {
        next.save(room)?;
    }
    Ok(())
}

pub(crate) fn live_start(room: &RoomLock) -> Result<()> {
    let state = load(room)?;
    ensure!(
        !state.pending(),
        "finish the pending save recovery before starting the room"
    );
    if let RecoveryState::Observed { files } = state {
        for (shard, failed) in files {
            require_session(room, &shard, &failed.session_id)?;
            require_target_file(room, &shard, &failed.session_id, &failed.world_file)?;
        }
    }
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
    RecoveryState::Used {}.save(room)
}

pub(crate) fn reset_after_stable(room: &mut RoomLock, continuous: Duration) -> Result<()> {
    if continuous >= STABLE_RESET && matches!(load(room)?, RecoveryState::Used {}) {
        RecoveryState::Clear {}.save(room)?;
    }
    Ok(())
}

impl FixedTarget {
    pub(crate) fn check_files(&self, room: &RoomLock, required: &BTreeSet<String>) -> Result<()> {
        ensure!(
            self.shards.keys().eq(required.iter()),
            Error::configuration(
                "recovery",
                format!(
                    "persisted recovery target in {} differs from native shard topology",
                    room.directory().join(crate::files::STATE_FILE).display()
                )
            )
        );
        for (name, shard) in &self.shards {
            let saved = &shard.target;
            require_target_file(room, name, &saved.session_id, &saved.world_file)?;
        }
        Ok(())
    }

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
                let path = native_path(name, &file.session_id, &file.world_file)?;
                ensure!(
                    path.file_name()
                        .and_then(|part| part.to_str())
                        .and_then(crate::saves::snapshot_id)
                        == Some(file.snapshot_id),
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
                    digest.len() == 64 && digest.bytes().all(|ch| ch.is_ascii_hexdigit()),
                    "invalid rollback fingerprint on {name}"
                );
            }
        }
        Ok(())
    }
}

pub(crate) fn select_target(
    room: &mut RoomLock,
    required: &BTreeSet<String>,
    catalogs: &Catalogs,
) -> Result<FixedTarget> {
    let RecoveryState::Confirmed { files } = load(room)? else {
        anyhow::bail!("automatic rollback requires repeated native load evidence");
    };
    let latest = latest_room(required, catalogs)?;
    let failed = files
        .iter()
        .map(|(name, file)| {
            let current = latest.get(name).context("failed shard is missing")?;
            ensure!(
                file.session_id == current.session_id && file.world_file == current.world_file,
                "native world changed on {name}"
            );
            Ok(current.snapshot_id)
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .min()
        .context("no failed world")?;
    let snapshot_id = previous_target(&latest, catalogs, failed)
        .context("no earlier complete snapshot shared by all shards")?;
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
    Ok(target)
}

pub(crate) fn replay_shards(
    room: &RoomLock,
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
        if current == shard.target && disk.before == shard.after {
            continue;
        }
        ensure!(
            current == shard.original && disk.before == shard.before,
            "world or player progress on {name} differs from the recorded rollback"
        );
        pending.insert(name);
    }
    Ok(pending)
}

pub(crate) fn verify_applied(room: &RoomLock, name: &str, shard: &ShardPlan) -> Result<()> {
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
            let mut ids = BTreeSet::new();
            ensure!(
                catalog
                    .snapshots
                    .iter()
                    .all(|snapshot| ids.insert(snapshot.snapshot_id)),
                "duplicate snapshot identity"
            );
            let latest = catalog
                .snapshots
                .iter()
                .find(|snapshot| snapshot.world_file.as_deref() == Some(&catalog.latest_world_file))
                .context("latest snapshot is absent from its catalog")?;
            ensure!(
                !catalog
                    .snapshots
                    .iter()
                    .any(|other| other.world_file.is_some()
                        && other.snapshot_id > latest.snapshot_id),
                "native catalog has world files newer than the selected snapshot on {name}"
            );
            Ok((name.clone(), saved(catalog, latest)?))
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
mod tests {
    use super::*;
    use serde_json::json;

    fn path(session: &str, id: u64) -> String {
        format!("save/session/{session}/{id:010}")
    }

    fn catalogs() -> (BTreeSet<String>, Catalogs) {
        let required = BTreeSet::from(["Caves".into(), "Master".into()]);
        let catalogs = ["Caves", "Master"]
            .into_iter()
            .map(|name| {
                let session = format!("SESSION_{name}");
                let snapshots = [54, 53, 52, 51]
                    .into_iter()
                    .map(|id| Snapshot {
                        snapshot_id: id,
                        world_file: Some(path(&session, id)),
                    })
                    .collect();
                (
                    name.to_owned(),
                    Catalog {
                        latest_world_file: path(&session, 54),
                        session_id: session,
                        snapshots,
                    },
                )
            })
            .collect();
        (required, catalogs)
    }

    #[test]
    fn clear_and_used_refuse_pending_recovery_fields() {
        for phase in ["clear", "used"] {
            let document = json!({"recovery":{"phase":phase,"target":{"snapshot_id":52}}});
            assert!(decode(document.as_object().unwrap()).is_err());
        }
    }

    #[test]
    fn repeated_decode_pins_the_nearest_common_save_and_resumes_only_old_shards() {
        let dir = tempfile::tempdir().unwrap();
        let mut room = RoomLock::try_acquire(dir.path()).unwrap();
        let (required, mut catalogs) = catalogs();
        catalogs
            .get_mut("Caves")
            .unwrap()
            .snapshots
            .retain(|s| s.snapshot_id != 53);
        for (name, catalog) in &catalogs {
            let save = dir.path().join(name).join("save");
            std::fs::create_dir_all(&save).unwrap();
            std::fs::write(
                save.join("shardindex"),
                format!(
                    r#"return {{session_id="{}",server={{}}}}"#,
                    catalog.session_id
                ),
            )
            .unwrap();
            for snapshot in &catalog.snapshots {
                let path = dir
                    .path()
                    .join(name)
                    .join(snapshot.world_file.as_ref().unwrap());
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, format!("world {}", snapshot.snapshot_id)).unwrap();
            }
        }
        let player = dir.path().join("Master/save/session/SESSION_Master/player");
        std::fs::create_dir(&player).unwrap();
        let retained = player.join("0000000052");
        let newest = player.join("0000000055");
        std::fs::write(&retained, "recent player").unwrap();
        std::fs::write(&newest, "newest player").unwrap();
        let failed = |name: &str| FailedLoad {
            session_id: catalogs[name].session_id.clone(),
            world_file: catalogs[name].latest_world_file.clone(),
        };
        let failure = Failure::LoadFailure {
            shards: [("Master".into(), failed("Master"))].into(),
        };
        observe_failure(&mut room, &failure).unwrap();
        let index = dir.path().join("Master/save/shardindex");
        let correct = std::fs::read(&index).unwrap();
        std::fs::write(&index, r#"return {session_id="OTHER",server={}}"#).unwrap();
        assert!(live_start(&room).is_err());
        std::fs::write(&index, correct).unwrap();
        live_start(&room).unwrap();
        assert!(select_target(&mut room, &required, &catalogs).is_err());
        observe_failure(&mut room, &Failure::Retryable).unwrap();
        assert_eq!(load(&room).unwrap(), RecoveryState::Clear {});
        observe_failure(&mut room, &failure).unwrap();
        let both = Failure::LoadFailure {
            shards: [
                ("Master".into(), failed("Master")),
                ("Caves".into(), failed("Caves")),
            ]
            .into(),
        };
        observe_failure(&mut room, &both).unwrap();
        assert!(
            matches!(load(&room).unwrap(), RecoveryState::Confirmed { files } if files.len() == 1 && files.contains_key("Master"))
        );
        let mut gap = catalogs.clone();
        gap.get_mut("Caves")
            .unwrap()
            .snapshots
            .retain(|s| s.snapshot_id != 52);
        assert!(
            select_target(&mut room, &required, &gap)
                .unwrap_err()
                .to_string()
                .contains("55 to 51")
        );
        assert!(newest.exists());
        let location = player.join("savelocation");
        let moves = |entries: &[(u32, u32)]| {
            let mut result = vec![0x81];
            for (id, shard) in entries {
                result.extend(id.to_be_bytes());
                result.extend(shard.to_be_bytes());
            }
            result
        };
        let original_location = moves(&[(52, 2), (54, 1)]);
        for invalid in [vec![0x82], vec![0x81, 0], moves(&[(55, 1), (52, 2)])] {
            std::fs::write(&location, invalid).unwrap();
            let error = select_target(&mut room, &required, &catalogs).unwrap_err();
            assert!(format!("{error:#}").contains("player location"));
        }
        std::fs::write(&location, moves(&[(52, 2), (56, 1)])).unwrap();
        assert!(
            select_target(&mut room, &required, &catalogs)
                .unwrap_err()
                .to_string()
                .contains("56 to 52")
        );
        std::fs::write(&location, &original_location).unwrap();
        let target = select_target(&mut room, &required, &catalogs).unwrap();
        assert_eq!(target.snapshot_id, 52);
        drop(room);
        let mut room = RoomLock::try_acquire(dir.path()).unwrap();
        let RecoveryState::Pinned { target } = load(&room).unwrap() else {
            panic!()
        };
        std::fs::write(&location, moves(&[(52, 1), (54, 1)])).unwrap();
        assert!(replay_shards(&room, &target, &catalogs).is_err());
        std::fs::write(&location, &original_location).unwrap();
        std::fs::write(&retained, "rewritten at same number").unwrap();
        assert!(replay_shards(&room, &target, &catalogs).is_err());
        std::fs::write(&retained, "recent player").unwrap();
        assert_eq!(replay_shards(&room, &target, &catalogs).unwrap(), required);
        let master = catalogs.get_mut("Master").unwrap();
        master.latest_world_file = path(&master.session_id, 52);
        master.snapshots.retain(|s| s.snapshot_id <= 52);
        for id in [53, 54] {
            std::fs::remove_file(dir.path().join("Master").join(path(&master.session_id, id)))
                .unwrap();
        }
        assert!(replay_shards(&room, &target, &catalogs).is_err());
        std::fs::remove_file(&newest).unwrap();
        assert!(replay_shards(&room, &target, &catalogs).is_err());
        std::fs::write(&location, moves(&[(52, 2)])).unwrap();

        assert_eq!(
            replay_shards(&room, &target, &catalogs).unwrap(),
            BTreeSet::from(["Caves".into()])
        );
        mark_prepared(&mut room, &target).unwrap();
        observe_failure(&mut room, &failure).unwrap();
        reset_after_stable(&mut room, STABLE_RESET - Duration::from_secs(1)).unwrap();
        assert_eq!(load(&room).unwrap(), RecoveryState::Used {});
        assert!(select_target(&mut room, &required, &catalogs).is_err());
        reset_after_stable(&mut room, STABLE_RESET).unwrap();
        assert_eq!(load(&room).unwrap(), RecoveryState::Clear {});
    }

    fn failed_driver(shard: &str) -> DriverState {
        DriverState {
            shard: shard.into(),
            pid: 1,
            process_id: ulid::Ulid::generate().to_string(),
            nonce: "fixture".into(),
            generation: None,
            generation_changes: 0,
            native_ready: false,
            ready: false,
            running: false,
            stopping: false,
            exit: Some(ExitSummary {
                returncode: Some(1),
                forced: false,
                output_drained: true,
                protocol_error: None,
                stats: Default::default(),
            }),
            native_diagnostics: Default::default(),
            load_failure: None,
            session_id: None,
            health: None,
            runtime: None,
            last_native_save: None,
            last_control: None,
            control_count: 0,
            failure: None,
            telemetry_sequence: 0,
            telemetry_gaps: 0,
            invalid_telemetry: 0,
            stale_telemetry: 0,
            telemetry_rejections: Default::default(),
            last_telemetry_rejection: None,
            unmatched_replies: 0,
            recent_request: None,
        }
    }

    #[test]
    fn only_verified_native_decode_failures_allow_rollback() {
        let record = json!({"nonce":"fixture","generation":1,"event":"world_load_failed",
            "session_id":"SESSION","world_file":"session/SESSION/0000000002","phase":"decode",
            "reason":"parse_failed","read_succeeded":true,"callback_entered":false,"source_bytes":4,"decoder_unchanged":true});
        let classify = |states: &[DriverState]| {
            super::classify(
                &states
                    .iter()
                    .map(|state| {
                        (
                            state.shard.clone(),
                            ShardFailure::capture(Some(state), true),
                        )
                    })
                    .collect(),
                &FailureTrigger {
                    command: None,
                    kind: FailureTriggerKind::Operation,
                    stage: FailureStage::Startup,
                    code: Some(ErrorCode::Timeout),
                    operation_id: None,
                    observed_at_ms: 0,
                    force_requested: false,
                },
            )
        };
        let mut state = failed_driver("Master");
        state.generation = Some(1);
        state.load_failure = Some(record.clone());
        assert!(
            matches!(classify(std::slice::from_ref(&state)), Failure::LoadFailure {shards} if shards["Master"].world_file == "session/SESSION/0000000002")
        );
        let mut caves = state.clone();
        caves.shard = "Caves".into();
        caves.load_failure.as_mut().unwrap()["world_file"] = json!("session/SESSION/0000000001");
        for states in [[state.clone(), caves.clone()], [caves, state.clone()]] {
            let Failure::LoadFailure { shards } = classify(&states) else {
                panic!("expected both failed world files");
            };
            assert_eq!(shards.len(), 2);
            assert_eq!(shards["Master"].world_file, "session/SESSION/0000000002");
            assert_eq!(shards["Caves"].world_file, "session/SESSION/0000000001");
        }
        for (field, value) in BTreeMap::from([
            ("phase", json!("read")),
            ("read_succeeded", json!(false)),
            ("callback_entered", json!(true)),
            ("source_bytes", json!(0)),
            ("reason", json!("native_error")),
            ("decoder_unchanged", json!(false)),
            ("nonce", json!("stale")),
            ("generation", json!(2)),
            ("world_file", json!("session/SESSION/../outside")),
        ]) {
            let mut changed = state.clone();
            changed.load_failure.as_mut().unwrap()[field] = value;
            assert!(matches!(classify(&[changed]), Failure::Unknown), "{field}");
        }
        let mut ready = state.clone();
        ready.load_failure = None;
        ready.native_ready = true;
        ready.runtime = Some(json!({"session_id":"SESSION"}));
        ready.session_id = Some("SESSION".into());
        assert!(matches!(
            classify(std::slice::from_ref(&ready)),
            Failure::Retryable
        ));
        ready.exit.as_mut().unwrap().output_drained = false;
        assert!(matches!(classify(&[ready]), Failure::Unknown));
    }
}

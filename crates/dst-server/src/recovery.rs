//! Native load evidence and the single automatic rollback for a room.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    driver::{DriverErrorCode, DriverState},
    files::RoomLock,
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

pub(crate) fn needs_repair(error: &Error) -> bool {
    use RecoveryErrorReason::*;
    error.code == ErrorCode::Invalid
        || matches!(
            serde_json::from_value(error.details["reason"].clone()),
            Ok(MissingSession
                | SessionChanged
                | CurrentSaveChanged
                | MissingLatest
                | MissingWorldFile
                | TargetNotFound
                | TargetPathMismatch
                | TargetIsNewer
                | CurrentNotFound
                | InvalidPath)
        )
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
        valid_text(file, 4096) && !file.contains('\\'),
        "invalid native world path"
    );
    let relative = file.strip_prefix("save/").unwrap_or(file);
    let parts: Vec<_> = relative.split('/').collect();
    ensure!(
        parts.len() == 3
            && parts[0] == "session"
            && parts[1] == session
            && parts
                .iter()
                .all(|part| !part.is_empty() && !matches!(*part, "." | "..")),
        "native world path does not belong to its session"
    );
    Ok(Path::new(shard).join("save").join(relative))
}

pub(crate) fn nonempty_world_file(room: &RoomLock, path: &Path) -> bool {
    room.open_regular(path)
        .is_ok_and(|file| file.metadata().is_ok_and(|metadata| metadata.len() > 0))
}

pub(crate) fn require_target_file(
    room: &RoomLock,
    shard: &str,
    session: &str,
    file: &str,
) -> Result<()> {
    let path = native_path(shard, session, file).map_err(|error| {
        Error::new(ErrorCode::Protocol, error.to_string()).with_details(serde_json::json!({
            "shard": shard, "reason": RecoveryErrorReason::InvalidPath,
        }))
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
pub struct FixedTarget {
    pub snapshot_id: u64,
    pub original: SavedRoom,
    pub shards: SavedRoom,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecoveryState {
    pub failed: BTreeMap<String, FailedLoad>,
    pub confirmed: bool,
    pub target: Option<FixedTarget>,
    pub used: bool,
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

pub fn load(room: &RoomLock) -> Result<RecoveryState> {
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
    if value.get("restarts_used").is_some() {
        ensure!(
            value["restarts_used"].is_u64()
                && value
                    .as_object()
                    .is_some_and(|fields| fields.keys().all(|key| matches!(
                        key.as_str(),
                        "restarts_used"
                            | "last_open_window_ms"
                            | "closed"
                            | "retry"
                            | "target"
                            | "last_failure"
                    ))),
            "invalid 0.6 recovery record"
        );
        ensure!(
            ["retry", "target", "closed"]
                .iter()
                .all(|key| value[key].is_null()),
            "unfinished 0.6 recovery in .dst-server.json requires the previous Agent or operator review"
        );
        return Ok(RecoveryState::default());
    }
    let state: RecoveryState = serde_json::from_value(value.clone())?;
    ensure!(
        !state.confirmed || !state.failed.is_empty(),
        "confirmed recovery lacks a failed world"
    );
    ensure!(
        !state.used || state.failed.is_empty() && state.target.is_none(),
        "spent rollback still has pending evidence"
    );
    for (name, file) in &state.failed {
        crate::configuration::validate_configured_shard_name(name)?;
        native_path(name, &file.session_id, &file.world_file)?;
    }
    if let Some(target) = &state.target {
        ensure!(
            state.confirmed
                && !state.used
                && !target.shards.is_empty()
                && target.shards.keys().eq(target.original.keys()),
            "incomplete rollback target"
        );
        for (name, failure) in &state.failed {
            ensure!(
                target
                    .original
                    .get(name)
                    .is_some_and(|original| original.session_id == failure.session_id
                        && original.world_file == failure.world_file
                        && original.snapshot_id > target.snapshot_id),
                "pinned rollback on {name} does not precede the failed world"
            );
        }
        for (name, saved) in &target.shards {
            crate::configuration::validate_configured_shard_name(name)?;
            let original = &target.original[name];
            for file in [original, saved] {
                verify_saved(file)?;
                native_path(name, &file.session_id, &file.world_file)?;
            }
            ensure!(
                saved.session_id == original.session_id
                    && saved.snapshot_id == target.snapshot_id
                    && original
                        .snapshot_id
                        .checked_sub(saved.snapshot_id)
                        .is_some_and(|gap| gap <= MAX_SNAPSHOT_GAP),
                "invalid rollback range"
            );
        }
    }
    Ok(state)
}

impl RecoveryState {
    fn save(&self, room: &mut RoomLock) -> Result<()> {
        room.update_state(|document| {
            document.remove("agent_run");
            document.insert("recovery".into(), serde_json::to_value(self)?);
            decode(document)?;
            Ok(())
        })
    }
}

pub(crate) fn observe_failure(room: &mut RoomLock, failure: &Failure) -> Result<()> {
    let mut state = load(room)?;
    if state.used || state.target.is_some() {
        return Ok(());
    }
    let files = match failure {
        Failure::LoadFailure { shards } => shards.clone(),
        _ if state.failed.is_empty() => return Ok(()),
        _ => BTreeMap::new(),
    };
    state.confirmed = files
        .iter()
        .any(|(name, file)| state.failed.get(name) == Some(file));
    state.failed = files;
    state.save(room)
}

pub(crate) fn live_start(room: &RoomLock) -> Result<()> {
    let state = load(room)?;
    ensure!(
        state.target.is_none() && !state.confirmed,
        "finish the pending save recovery before starting the room"
    );
    for (shard, failed) in &state.failed {
        require_target_file(room, shard, &failed.session_id, &failed.world_file)?;
    }
    Ok(())
}

pub(crate) fn clear_failed_loads(room: &mut RoomLock) -> Result<()> {
    let mut state = load(room)?;
    if !state.failed.is_empty() {
        state.failed.clear();
        state.confirmed = false;
        state.save(room)?;
    }
    Ok(())
}

pub(crate) fn mark_prepared(room: &mut RoomLock) -> Result<()> {
    let mut state = load(room)?;
    ensure!(state.target.is_some() && !state.used, "no pending rollback");
    state.target = None;
    state.failed.clear();
    state.confirmed = false;
    state.used = true;
    state.save(room)
}

pub(crate) fn reset_after_stable(room: &mut RoomLock, continuous: Duration) -> Result<()> {
    if continuous >= STABLE_RESET && load(room)?.used {
        RecoveryState::default().save(room)?;
    }
    Ok(())
}

pub(crate) fn select_target(
    room: &mut RoomLock,
    required: &BTreeSet<String>,
    catalogs: &Catalogs,
) -> Result<FixedTarget> {
    let mut state = load(room)?;
    ensure!(
        state.confirmed && !state.used && state.target.is_none(),
        "automatic rollback requires repeated native load evidence"
    );
    let latest = latest_room(required, catalogs)?;
    let earliest = state
        .failed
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
    let target = previous_target(&latest, catalogs, earliest)
        .map_err(|reason| anyhow::anyhow!("no safe rollback for this room: {reason:?}"))?;
    state.target = Some(target.clone());
    state.save(room)?;
    Ok(target)
}

pub(crate) fn replay_shards(target: &FixedTarget, catalogs: &Catalogs) -> Result<BTreeSet<String>> {
    let latest = latest_room(&target.shards.keys().cloned().collect(), catalogs)?;
    let mut pending = BTreeSet::new();
    for (name, current) in latest {
        if current == target.shards[&name] {
            continue;
        }
        ensure!(
            current == target.original[&name],
            "{name} is at neither the original nor the target snapshot"
        );
        pending.insert(name);
    }
    Ok(pending)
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
) -> std::result::Result<FixedTarget, ClosedReason> {
    let newest = latest
        .values()
        .map(|saved| saved.snapshot_id)
        .max()
        .unwrap();
    let oldest = latest
        .values()
        .map(|saved| saved.snapshot_id)
        .min()
        .unwrap();
    let first = catalogs.values().next().unwrap();
    let selected = first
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
        .ok_or(ClosedReason::NoPreviousCompleteSnapshot)?;
    if newest - selected > MAX_SNAPSHOT_GAP {
        return Err(ClosedReason::SnapshotGapExceeded);
    }
    let mut shards = BTreeMap::new();
    for (name, catalog) in catalogs {
        let snapshot = catalog
            .snapshots
            .iter()
            .find(|snapshot| snapshot.snapshot_id == selected)
            .unwrap();
        let target = saved(catalog, snapshot).map_err(|_| ClosedReason::UnprovenSnapshots)?;
        shards.insert(name.clone(), target);
    }
    Ok(FixedTarget {
        snapshot_id: selected,
        shards,
        original: latest.clone(),
    })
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
                let snapshots = [54, 53, 52, 50]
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
    fn repeated_decode_pins_the_nearest_common_save_and_resumes_only_old_shards() {
        let dir = tempfile::tempdir().unwrap();
        let mut room = RoomLock::try_acquire(dir.path()).unwrap();
        let (required, mut catalogs) = catalogs();
        catalogs
            .get_mut("Caves")
            .unwrap()
            .snapshots
            .retain(|s| s.snapshot_id != 53);
        let master = &catalogs["Master"];
        let failure = Failure::LoadFailure {
            shards: BTreeMap::from([(
                "Master".into(),
                FailedLoad {
                    session_id: master.session_id.clone(),
                    world_file: master.latest_world_file.clone(),
                },
            )]),
        };
        observe_failure(&mut room, &failure).unwrap();
        assert!(select_target(&mut room, &required, &catalogs).is_err());
        observe_failure(&mut room, &Failure::Retryable).unwrap();
        assert!(load(&room).unwrap().failed.is_empty());
        observe_failure(&mut room, &failure).unwrap();
        observe_failure(&mut room, &failure).unwrap();
        let mut gap = catalogs.clone();
        gap.get_mut("Caves")
            .unwrap()
            .snapshots
            .retain(|s| s.snapshot_id != 52);
        assert!(select_target(&mut room, &required, &gap).is_err());
        assert!(load(&room).unwrap().target.is_none());
        let target = select_target(&mut room, &required, &catalogs).unwrap();
        assert_eq!(target.snapshot_id, 52);
        assert!(target.original.values().all(|s| s.snapshot_id == 54));
        drop(room);
        let mut room = RoomLock::try_acquire(dir.path()).unwrap();
        let target = load(&room).unwrap().target.unwrap();
        let master = catalogs.get_mut("Master").unwrap();
        master.latest_world_file = path(&master.session_id, 53);
        master.snapshots.retain(|s| s.snapshot_id <= 53);
        assert!(replay_shards(&target, &catalogs).is_err());
        let master = catalogs.get_mut("Master").unwrap();
        master.latest_world_file = path(&master.session_id, 52);
        master.snapshots.retain(|s| s.snapshot_id <= 52);
        assert_eq!(
            replay_shards(&target, &catalogs).unwrap(),
            BTreeSet::from(["Caves".into()])
        );
        mark_prepared(&mut room).unwrap();
        observe_failure(&mut room, &failure).unwrap();
        reset_after_stable(&mut room, STABLE_RESET - Duration::from_secs(1)).unwrap();
        assert!(load(&room).unwrap().used);
        assert!(select_target(&mut room, &required, &catalogs).is_err());
        reset_after_stable(&mut room, STABLE_RESET).unwrap();
        assert_eq!(load(&room).unwrap(), RecoveryState::default());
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

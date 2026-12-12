//! Persistent shard control. Written commands keep the native channel until their reply or deadline.

mod control;
mod observation;
pub(crate) mod protocol;
use control::GeneratedWorld;
pub use control::LoadFailure;
pub(crate) use observation::Peer;
pub use observation::{Health, Runtime};
use protocol::handle_line;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result as SetupResult, ensure};
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex as AsyncMutex, Semaphore, mpsc, oneshot, watch},
    time::{Instant, sleep, timeout_at},
};
use ulid::Ulid;

use crate::{
    bounded,
    configuration::Cluster,
    events::{JsonPosition, RejectionReason},
    files::{RoomLock, RoomReader},
    process::{
        EventKind, ExitReport, ExitSummary, GameProcess, MAX_PROTOCOL_LINE_BYTES,
        MAX_REQUEST_BYTES, NativeDiagnostics, ProcessOutput, ProcessSpec, StreamKind,
        native_message, write_request,
    },
    recovery::SavedShard,
};

const MAX_PENDING: usize = 64;
const RELAY_SLOTS: usize = 1024;
const RELAY_BYTES: usize = 8 * 1024 * 1024;
const NATIVE_BUSY_RETRY: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recording {
    /// Record player activity in the room's Turso database when opened by RoomRuntime or Agent.
    pub statistics: bool,
    /// Publish gameplay events to the room's log outputs.
    pub game_logs: bool,
}

impl Recording {
    pub const OFF: Self = Self {
        statistics: false,
        game_logs: false,
    };
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            statistics: true,
            game_logs: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub enum DriverControl {
    #[default]
    Normal,
    CaptureGeneration,
    Recovery(RecoveryRequest),
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RecoveryRequest {
    Catalog {
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    Apply {
        #[serde(flatten)]
        target: SavedShard,
        #[serde(flatten)]
        original: Option<OriginalSnapshot>,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct OriginalSnapshot {
    #[serde(rename = "original_id")]
    pub snapshot_id: u64,
    #[serde(rename = "original_file")]
    pub world_file: String,
}

impl RecoveryRequest {
    pub(crate) fn mode(&self) -> &'static str {
        match self {
            Self::Catalog { .. } => "catalog",
            Self::Apply { .. } => "apply",
        }
    }

    fn validate(&self) -> SetupResult<()> {
        let text = |value: &str, limit| {
            !value.is_empty() && value.len() <= limit && !value.contains(['\0', '\r', '\n'])
        };
        let ids = 1..=crate::model::MAX_SAFE_INTEGER;
        let session = match self {
            Self::Catalog { session_id } => session_id.as_deref(),
            Self::Apply { target, original } => {
                ensure!(
                    ids.contains(&target.snapshot_id),
                    "invalid recovery snapshot"
                );
                ensure!(text(&target.world_file, 4096), "invalid recovery path");
                if let Some(original) = original {
                    ensure!(
                        ids.contains(&original.snapshot_id) && text(&original.world_file, 4096),
                        "invalid original recovery snapshot"
                    );
                }
                Some(target.session_id.as_str())
            }
        };
        ensure!(
            session.is_none_or(|value| text(value, 128)),
            "invalid recovery session"
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct DriverOptions {
    pub recording: Recording,
    pub control: DriverControl,
    pub extra_args: Vec<OsString>,
}

impl Default for DriverOptions {
    fn default() -> Self {
        Self {
            recording: Recording::default(),
            control: DriverControl::Normal,
            extra_args: vec!["-skip_update_server_mods".into()],
        }
    }
}

impl DriverOptions {
    pub(crate) fn validate_live(&self) -> crate::model::Result<()> {
        if !matches!(self.control, DriverControl::Normal) {
            return Err(crate::model::Error::invalid(
                "control",
                "live games require empty driver control options",
            ));
        }
        for arg in &self.extra_args {
            let arg = arg.to_string_lossy();
            let flag = arg
                .split('=')
                .next()
                .unwrap_or(&arg)
                .trim_start_matches('-');
            if arg.starts_with('-')
                && [
                    "persistent_storage_root",
                    "conf_dir",
                    "cluster",
                    "shard",
                    "ugc_directory",
                    "monitor_parent_process",
                    "external_port",
                ]
                .iter()
                .any(|owned| flag.eq_ignore_ascii_case(owned))
            {
                return Err(crate::model::Error::invalid(
                    "extra_args",
                    format!("the room manages {arg}"),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn encode(
        &self,
        nonce: &str,
        next_world: Option<(u64, u32)>,
    ) -> SetupResult<Vec<u8>> {
        let mut options = json!({"driver": {"nonce": nonce, "recording": self.recording}});
        if let Some((generation, seed)) = next_world {
            ensure!(
                matches!(self.control, DriverControl::Normal),
                "regeneration requires a live game"
            );
            options["driver"]["control"] =
                json!({"regenerate": {"generation":generation, "seed":seed}});
        }
        match &self.control {
            DriverControl::Normal => {}
            DriverControl::CaptureGeneration => {
                options["driver"]["control"] = json!({"capture_generation":true});
            }
            DriverControl::Recovery(request) => {
                request.validate()?;
                options["driver"]["control"] = json!({"recovery":request});
            }
        }
        let encoded = serde_json::to_vec(&options)?;
        ensure!(
            encoded.len() < MAX_PROTOCOL_LINE_BYTES,
            "driver options exceed the native size limit"
        );
        Ok(encoded)
    }

    /// The shards about to launch read the same nonce and options on every Lua reload.
    pub fn save<'a>(
        &self,
        room: &RoomLock,
        shards: impl IntoIterator<Item = &'a str>,
    ) -> SetupResult<String> {
        let nonce = Ulid::generate().to_string();
        let encoded = self.encode(&nonce, None)?;
        for shard in shards {
            room.write_driver_options(shard, &encoded)
                .with_context(|| {
                    format!(
                        "write {}",
                        room.directory()
                            .join(shard)
                            .join("dst_server_driver.json")
                            .display()
                    )
                })
                .map_err(crate::configuration::launch_error)?;
        }
        Ok(nonce)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverErrorCode {
    InvalidRequest,
    NotReady,
    Busy,
    Unsupported,
    NotFound,
    StaleReference,
    Lua,
    Unknown,
    Timeout,
    Transport,
    Protocol,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlFailureReason {
    Json,
    Identity,
    Generation,
    Bootstrap,
    Rpc,
    Control,
    Lifecycle,
    Length,
    Transport,
    InvalidFrame,
}

impl ControlFailureReason {
    fn error(self, message: impl Into<String>) -> DriverError {
        let code = match self {
            Self::Transport => DriverErrorCode::Transport,
            _ => DriverErrorCode::Protocol,
        };
        DriverError {
            reason: Some(self),
            ..DriverError::new(code, message)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct DriverError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<ControlFailureReason>,
    pub code: DriverErrorCode,
    pub message: String,
    pub request_id: Option<String>,
    pub written: bool,
    pub accepted: bool,
}

impl DriverError {
    fn new(code: DriverErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            reason: None,
            message: message.into(),
            request_id: None,
            written: false,
            accepted: false,
        }
    }

    pub(crate) fn is_indeterminate_write(&self) -> bool {
        self.written
            && matches!(
                self.code,
                DriverErrorCode::Unknown
                    | DriverErrorCode::Timeout
                    | DriverErrorCode::Transport
                    | DriverErrorCode::Protocol
            )
    }
}

pub type DriverResult<T> = Result<T, DriverError>;

#[derive(Clone, Debug, Serialize)]
pub struct RequestRecord {
    pub id: String,
    pub method: String,
    pub generation: u64,
    pub written: bool,
    pub accepted: bool,
    pub completed: bool,
    pub error: Option<DriverError>,
}

pub(crate) fn native_query(method: &str) -> bool {
    matches!(
        method,
        "locate_player" | "is_connected" | "check_vote_access"
    ) || crate::model::METHODS
        .iter()
        .any(|entry| entry.name == method && !entry.mutation)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlEvent {
    WorldLoadStarted,
    WorldLoadDecoded,
    WorldLoadFailed,
    WorldFileMissing,
    GeneratedWorld,
    RecoveryApplied,
    RecoveryCatalog,
    RecoveryFailed,
    ShutdownActivity,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DriverState {
    pub shard: String,
    pub pid: u32,
    pub process_id: String,
    pub nonce: String,
    pub generation: Option<u64>,
    pub generation_changes: u64,
    pub native_ready: bool,
    pub ready: bool,
    pub running: bool,
    pub stopping: bool,
    pub exit: Option<ExitSummary>,
    pub native_diagnostics: NativeDiagnostics,
    pub load_failure: Option<LoadFailure>,
    pub session_id: Option<String>,
    pub health: Option<Health>,
    pub runtime: Option<Runtime>,
    pub has_saved: bool,
    pub last_control: Option<ControlEvent>,
    /// Required evidence in this generation, including repeated acknowledgements.
    pub control_count: u64,
    /// Driver control errors remain separate from the Process exit report.
    pub failure: Option<DriverError>,
    pub telemetry_sequence: u64,
    pub telemetry_gaps: u64,
    pub invalid_telemetry: u64,
    pub stale_telemetry: u64,
    pub telemetry_rejections: BTreeMap<RejectionReason, u64>,
    pub last_telemetry_rejection: Option<TelemetryRejection>,
    pub unmatched_replies: u64,
    pub recent_request: Option<RequestRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TelemetryRejection {
    pub source: StreamKind,
    pub bytes: Option<usize>,
    pub reason: RejectionReason,
    pub position: Option<JsonPosition>,
}

impl DriverState {
    fn can_probe(&self) -> bool {
        self.running
            && !self.stopping
            && self.failure.is_none()
            && self.native_ready
            && self.health.is_some()
    }

    fn accepts(&self, method: &str) -> bool {
        self.ready || (method == "health" && self.can_probe())
    }

    pub fn login_retry_permitted(&self) -> bool {
        self.native_diagnostics.login_transport.is_some()
            && self.generation.is_none()
            && !self.native_ready
            && self.runtime.is_none()
            && self.session_id.is_none()
            && !self.has_saved
    }

    fn reject_telemetry(
        &mut self,
        source: StreamKind,
        bytes: Option<usize>,
        reason: RejectionReason,
        position: Option<JsonPosition>,
    ) {
        if matches!(
            reason,
            RejectionReason::Generation | RejectionReason::Sequence
        ) {
            self.stale_telemetry += 1;
        } else {
            self.invalid_telemetry += 1;
        }
        *self.telemetry_rejections.entry(reason).or_default() += 1;
        self.last_telemetry_rejection = Some(TelemetryRejection {
            source,
            bytes,
            reason,
            position,
        });
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum DriverEventKind {
    Lifecycle(Value),
    Control(Value),
    Telemetry(Box<crate::events::GameEvent>),
    Log(Value),
    Diagnostic(Value),
}

#[derive(Clone, Debug, Serialize)]
pub struct DriverEvent {
    pub id: String,
    #[serde(flatten)]
    pub kind: DriverEventKind,
    pub shard: String,
    pub nonce: String,
    pub observed_timestamp_ns: u64,
    pub generation: Option<u64>,
}

pub struct DriverEventSender {
    pub(crate) recorder: Option<crate::activity::Recorder>,
    pub(crate) game_logs: bool,
    events: bounded::Sender<DriverEvent>,
    dropped: Arc<AtomicU64>,
}

/// Events from one game process, including all of its world generations.
pub struct DriverEvents {
    events: mpsc::Receiver<bounded::Item<DriverEvent>>,
    dropped: Arc<AtomicU64>,
}

impl DriverEvents {
    /// Create the event sender to pass when starting one shard.
    pub fn channel() -> (DriverEventSender, Self) {
        let (tx, events) = bounded::channel(RELAY_SLOTS, RELAY_BYTES);
        let dropped = Arc::new(AtomicU64::new(0));
        (
            DriverEventSender {
                recorder: None,
                game_logs: true,
                events: tx,
                dropped: dropped.clone(),
            },
            Self { events, dropped },
        )
    }

    pub async fn recv(&mut self) -> Option<DriverEvent> {
        self.events.recv().await.map(bounded::Item::into_inner)
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub(crate) fn drop_counter(&self) -> Arc<AtomicU64> {
        self.dropped.clone()
    }
}

struct Pending {
    record: RequestRecord,
    result: Option<DriverResult<Value>>,
    response: Option<oneshot::Sender<DriverResult<Value>>>,
    // Each superseded command may still emit one untagged Busy or Done.
    earlier_commands: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    Wait,
    Immediate,
}

impl RequestRecord {
    fn error(&self, code: DriverErrorCode, message: &str) -> DriverError {
        DriverError {
            code,
            reason: None,
            message: message.into(),
            request_id: Some(self.id.clone()),
            written: self.written,
            accepted: self.accepted,
        }
    }

    fn interrupted(&self, read_error: DriverErrorCode, message: &str) -> DriverError {
        let code = if native_query(&self.method) {
            read_error
        } else {
            DriverErrorCode::Unknown
        };
        self.error(code, message)
    }
}

impl Pending {
    fn deliver(&mut self, result: DriverResult<Value>) {
        self.record.completed = true;
        self.record.error = result.as_ref().err().cloned();
        if let Some(response) = self.response.take() {
            let _ = response.send(result);
        }
    }
}

struct Shared {
    state: DriverState,
    invalid_since_frame: bool,
    lost_generation: Option<u64>,
    generated_world: Option<GeneratedWorld>,
    // Preloaders must emit exactly one control frame across the entire process.
    received_control: bool,
    recovery: Option<crate::preloader::Receipt>,
    stop_requested: bool,
    // Lua reports a local epoch; its public identity is allocated here.
    observation: Option<(u64, String)>,
    shutdown_activity: Option<(chrono::DateTime<chrono::Utc>, crate::policy::Presence)>,
    // An expired RPC can still owe a Done marker when shutdown starts.
    active: Option<Pending>,
    shutdown_rejected: Option<oneshot::Sender<()>>,
}

type StopCompletion = Option<DriverResult<ExitReport>>;

#[derive(Clone, Copy)]
pub(crate) struct StopDeadlines {
    pub native: Instant,
    pub terminate: Instant,
}

struct Stopping {
    completion: watch::Receiver<StopCompletion>,
    deadlines: watch::Sender<StopDeadlines>,
}

impl Stopping {
    fn tighten(&self, deadlines: StopDeadlines) {
        self.deadlines.send_if_modified(|current| {
            let native = current.native.min(deadlines.native);
            let terminate = current.terminate.min(deadlines.terminate);
            let changed = native != current.native || terminate != current.terminate;
            *current = StopDeadlines { native, terminate };
            changed
        });
    }
}

struct Inner {
    process: GameProcess,
    shared: Mutex<Shared>,
    snapshots: watch::Sender<DriverState>,
    native_command: Arc<AsyncMutex<()>>,
    slots: Arc<Semaphore>,
    pump_finished: watch::Receiver<bool>,
    stop: Mutex<Option<Stopping>>,
}

impl Inner {
    fn change<T>(&self, change: impl FnOnce(&mut Shared) -> T) -> T {
        let mut shared = self.shared.lock().expect("driver state lock");
        let result = change(&mut shared);
        shared.state.native_diagnostics = self.process.native_diagnostics();
        self.snapshots.send_replace(shared.state.clone());
        result
    }

    fn snapshot(&self) -> DriverState {
        let mut state = self.shared.lock().expect("driver state lock").state.clone();
        state.native_diagnostics = self.process.native_diagnostics();
        state
    }

    fn fail(&self, error: DriverError) {
        self.change(|shared| {
            let code = error.code;
            shared.state.failure.get_or_insert(error);
            shared.state.ready = false;
            if let Some(active) = &mut shared.active {
                active.deliver(Err(active
                    .record
                    .interrupted(code, "control failed after command dispatch began")));
                shared.state.recent_request = Some(active.record.clone());
            }
        });
        self.process.request_kill();
    }

    async fn waited(&self) -> DriverResult<ExitReport> {
        let report = self
            .process
            .wait()
            .await
            .map_err(|error| DriverError::new(DriverErrorCode::Transport, error.to_string()))?;
        let mut finished = self.pump_finished.clone();
        finished.wait_for(|done| *done).await.map_err(|_| {
            DriverError::new(
                DriverErrorCode::Transport,
                "driver pump ended without completing",
            )
        })?;
        Ok(report)
    }
}

struct Handle {
    inner: Arc<Inner>,
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.inner.process.request_kill();
    }
}

#[derive(Clone)]
pub struct Driver {
    handle: Arc<Handle>,
}

pub(crate) fn shard_process(
    room: &RoomReader,
    cluster: &Cluster,
    executable: &Path,
    shard: &str,
    extra_args: Vec<OsString>,
) -> SetupResult<ProcessSpec> {
    ensure!(
        cluster.directory == room.directory(),
        "cluster does not belong to the opened room"
    );
    ensure!(
        cluster
            .shards
            .iter()
            .any(|candidate| candidate.name == shard),
        "shard is not part of the validated cluster"
    );
    let program = executable
        .canonicalize()
        .with_context(|| format!("resolve game executable {}", executable.display()))?;
    let cwd = program
        .parent()
        .context("game executable has no directory")?
        .to_owned();
    let mut args = vec![
        "-persistent_storage_root".into(),
        room.directory().as_os_str().into(),
        "-conf_dir".into(),
        ".".into(),
        "-cluster".into(),
        ".".into(),
        "-shard".into(),
        shard.into(),
        "-ugc_directory".into(),
        room.directory().join("mods/ugc").into(),
        "-monitor_parent_process".into(),
        std::process::id().to_string().into(),
    ];
    args.extend(extra_args);
    args.push("-cloudserver".into());
    room.check_current_directory()?;
    Ok(ProcessSpec { program, args, cwd })
}

impl Driver {
    pub(crate) fn spawn(
        room: &RoomReader,
        cluster: &Cluster,
        executable: &Path,
        shard: &str,
        nonce: &str,
        extra_args: Vec<OsString>,
        events: Option<DriverEventSender>,
    ) -> crate::model::Result<Self> {
        shard_process(room, cluster, executable, shard, extra_args)
            .and_then(|spec| Self::attach(spec, nonce.to_owned(), shard.to_owned(), events))
            .with_context(|| format!("launch {} for {shard}", executable.display()))
            .map_err(crate::configuration::launch_error)
    }

    /// Attach the same driver to an explicit launch command, useful for isolated tests.
    pub fn attach(
        spec: ProcessSpec,
        nonce: String,
        shard: String,
        events: Option<DriverEventSender>,
    ) -> SetupResult<Self> {
        ensure!(
            Ulid::from_string(&nonce).is_ok_and(|id| id.to_string() == nonce),
            "nonce must be a canonical ULID"
        );
        ensure!(
            !shard.is_empty() && shard.len() <= 255 && !shard.contains(['\0', '\r', '\n']),
            "invalid shard name"
        );
        let (process, output) = GameProcess::spawn(spec)?;
        Ok(Self::start_pump(process, output, nonce, shard, events))
    }

    fn start_pump(
        process: GameProcess,
        output: ProcessOutput,
        nonce: String,
        shard: String,
        events: Option<DriverEventSender>,
    ) -> Self {
        let state = DriverState {
            shard,
            pid: process.pid(),
            process_id: Ulid::generate().to_string(),
            nonce,
            running: true,
            ..DriverState::default()
        };
        let (snapshots, _) = watch::channel(state.clone());
        let (finished, pump_finished) = watch::channel(false);
        let inner = Arc::new(Inner {
            process,
            shared: Mutex::new(Shared {
                state,
                invalid_since_frame: false,
                lost_generation: None,
                generated_world: None,
                received_control: false,
                recovery: None,
                stop_requested: false,
                shutdown_rejected: None,
                observation: None,
                shutdown_activity: None,
                active: None,
            }),
            snapshots,
            native_command: Arc::new(AsyncMutex::new(())),
            slots: Arc::new(Semaphore::new(MAX_PENDING)),
            pump_finished,
            stop: Mutex::new(None),
        });
        let pump = Pump {
            inner: inner.clone(),
            events,
        };
        tokio::spawn(pump.run(output, finished));
        Self {
            handle: Arc::new(Handle { inner }),
        }
    }

    pub fn snapshot(&self) -> DriverState {
        self.handle.inner.snapshot()
    }
    pub(crate) fn take_shutdown_activity(
        &self,
    ) -> Option<(chrono::DateTime<chrono::Utc>, crate::policy::Presence)> {
        let mut shared = self.handle.inner.shared.lock().expect("driver state lock");
        let receipt = shared.shutdown_activity.take()?;
        let exit = shared.state.exit.as_ref()?;
        (exit.is_clean() && shared.state.failure.is_none()).then_some(receipt)
    }

    pub(crate) fn take_recovery(&self) -> Option<crate::preloader::Receipt> {
        self.handle.inner.shared.lock().unwrap().recovery.take()
    }

    pub(crate) fn generated_world(&self) -> Option<GeneratedWorld> {
        self.handle
            .inner
            .shared
            .lock()
            .unwrap()
            .generated_world
            .clone()
    }

    /// Control and loss changes notify; a contiguous telemetry sequence only updates the value.
    pub fn watch(&self) -> watch::Receiver<DriverState> {
        self.handle.inner.snapshots.subscribe()
    }
    pub(crate) fn same_process(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.handle, &other.handle)
    }

    pub fn pid(&self) -> u32 {
        self.handle.inner.process.pid()
    }

    pub fn output_stats(&self) -> crate::process::OutputStats {
        self.handle.inner.process.stats()
    }

    pub fn request_kill(&self) {
        self.handle.inner.process.request_kill();
    }

    pub(crate) fn request_shutdown(&self, deadline: Instant) {
        self.handle.inner.process.request_shutdown(deadline);
    }

    pub(crate) fn tighten_stop(&self, deadlines: StopDeadlines) {
        if let Some(stop) = self
            .handle
            .inner
            .stop
            .lock()
            .expect("stop state lock")
            .as_ref()
        {
            stop.tighten(deadlines);
        }
    }

    pub async fn wait_ready(&self, duration: Duration) -> DriverResult<DriverState> {
        self.ready_after(None, deadline(duration)?).await
    }

    pub(crate) async fn ready_after(
        &self,
        generation: Option<u64>,
        deadline: Instant,
    ) -> DriverResult<DriverState> {
        let mut state = self.watch();
        loop {
            let snapshot = state.borrow_and_update().clone();
            if snapshot.ready && snapshot.generation > generation {
                return Ok(snapshot);
            }
            if !snapshot.running || snapshot.failure.is_some() {
                return Err(DriverError::new(
                    DriverErrorCode::NotReady,
                    snapshot
                        .failure
                        .map_or_else(|| "game process exited".into(), |error| error.message),
                ));
            }
            timeout_at(deadline, state.changed())
                .await
                .map_err(|_| {
                    DriverError::new(
                        DriverErrorCode::Timeout,
                        "driver readiness deadline exceeded",
                    )
                })?
                .map_err(|_| DriverError::new(DriverErrorCode::Transport, "driver state closed"))?;
        }
    }

    /// Cancellation discards an unsent command. After writing, the Driver owns its completion.
    pub async fn request(
        &self,
        method: &str,
        arguments: Value,
        duration: Duration,
    ) -> DriverResult<Value> {
        self.request_until(method, arguments, deadline(duration)?)
            .await
    }

    pub(crate) async fn request_until(
        &self,
        method: &str,
        arguments: Value,
        deadline: Instant,
    ) -> DriverResult<Value> {
        self.submit(method, arguments, deadline, Admission::Wait)
            .await?
            .await
    }

    /// A room-wide precondition is valid only for immediate dispatch.
    pub(crate) async fn submit_now(
        &self,
        method: &str,
        arguments: Value,
        duration: Duration,
    ) -> DriverResult<impl Future<Output = DriverResult<Value>> + use<>> {
        self.submit(method, arguments, deadline(duration)?, Admission::Immediate)
            .await
    }

    async fn submit(
        &self,
        method: &str,
        arguments: Value,
        deadline: Instant,
        admission: Admission,
    ) -> DriverResult<impl Future<Output = DriverResult<Value>> + use<>> {
        if !valid_method(method) || !arguments.is_object() {
            return Err(DriverError::new(
                DriverErrorCode::InvalidRequest,
                "method must be an identifier and arguments an object",
            ));
        }
        let inner = self.handle.inner.clone();
        let (generation, nonce) = {
            let state = inner.snapshots.borrow();
            let Some(generation) = state.generation.filter(|_| state.accepts(method)) else {
                return Err(DriverError::new(
                    DriverErrorCode::NotReady,
                    "shard control is not ready",
                ));
            };
            (generation, state.nonce.clone())
        };
        let (id, frame) = protocol::rpc_request(&nonce, generation, method, &arguments)?;
        let permit = inner.slots.clone().try_acquire_owned().map_err(|_| {
            DriverError::new(
                DriverErrorCode::Busy,
                "64 shard requests are already pending",
            )
        })?;
        let record = RequestRecord {
            id,
            method: method.into(),
            generation,
            written: false,
            accepted: false,
            completed: false,
            error: None,
        };
        let send = async {
            let native = timeout_at(deadline, inner.native_command.clone().lock_owned())
                .await
                .map_err(|_| {
                    record.error(DriverErrorCode::Timeout, "request expired before dispatch")
                })?;
            let pending = dispatch(&inner, &record, &frame, deadline).await?;
            Ok((native, pending))
        };
        let (native, pending) = match admission {
            Admission::Wait => send.await,
            Admission::Immediate => send.now_or_never().ok_or_else(|| {
                record.error(DriverErrorCode::Busy, "shard command channel is busy")
            })?,
        }?;
        let (mut response, receive) = oneshot::channel();
        tokio::spawn(async move {
            let result = finish(
                &inner,
                &record,
                &frame,
                deadline,
                pending,
                &mut response,
                admission,
            )
            .await;
            drop((permit, native));
            let _ = response.send(result);
        });
        Ok(async move {
            receive.await.map_err(|_| {
                DriverError::new(DriverErrorCode::Transport, "request worker stopped")
            })?
        })
    }

    pub async fn wait(&self) -> DriverResult<ExitReport> {
        self.handle.inner.waited().await
    }

    pub async fn kill(&self) -> DriverResult<ExitReport> {
        self.handle.inner.process.request_kill();
        self.wait().await
    }

    /// Native saving shutdown, followed by SIGTERM and SIGKILL when its deadline expires.
    /// The shared worker continues even when every stop caller cancels its wait.
    pub async fn stop(&self, grace: Duration) -> DriverResult<ExitReport> {
        let native = deadline(grace)?;
        let terminate = native.checked_add(Duration::from_secs(10)).ok_or_else(|| {
            DriverError::new(DriverErrorCode::InvalidRequest, "timeout is too large")
        })?;
        self.stop_until(StopDeadlines { native, terminate }).await
    }

    pub(crate) async fn stop_until(&self, deadlines: StopDeadlines) -> DriverResult<ExitReport> {
        let mut completion = {
            let mut stop = self.handle.inner.stop.lock().expect("stop state lock");
            let stopping = stop.get_or_insert_with(|| {
                let (complete, completion) = watch::channel(None);
                let (deadlines, changes) = watch::channel(deadlines);
                let inner = self.handle.inner.clone();
                tokio::spawn(async move {
                    complete.send_replace(Some(stop_native(&inner, changes).await));
                });
                Stopping {
                    completion,
                    deadlines,
                }
            });
            stopping.tighten(deadlines);
            stopping.completion.clone()
        };
        completion
            .wait_for(Option::is_some)
            .await
            .map_err(|_| DriverError::new(DriverErrorCode::Transport, "stop worker stopped"))?
            .clone()
            .expect("completed stop")
    }
}

fn deadline(duration: Duration) -> DriverResult<Instant> {
    if duration.is_zero() {
        return Err(DriverError::new(
            DriverErrorCode::InvalidRequest,
            "timeout must be positive",
        ));
    }
    Instant::now()
        .checked_add(duration)
        .ok_or_else(|| DriverError::new(DriverErrorCode::InvalidRequest, "timeout is too large"))
}

fn valid_method(method: &str) -> bool {
    !method.is_empty()
        && method.len() <= 128
        && method.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
        })
}

fn safe_integer(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .filter(|value| *value <= crate::model::MAX_SAFE_INTEGER)
}

async fn dispatch(
    inner: &Inner,
    record: &RequestRecord,
    frame: &[u8],
    deadline: Instant,
) -> DriverResult<oneshot::Receiver<DriverResult<Value>>> {
    let expired = || record.error(DriverErrorCode::Timeout, "request expired before dispatch");
    let send = inner.process.with_writable_input(|input| {
        inner.change(|shared| {
            if Instant::now() >= deadline {
                return Ok(Err(expired()));
            }
            if !shared.state.accepts(&record.method)
                || shared.state.generation != Some(record.generation)
            {
                return Ok(Err(DriverError::new(
                    DriverErrorCode::NotReady,
                    "shard generation or readiness changed before dispatch",
                )));
            }
            if shared
                .active
                .as_ref()
                .is_some_and(|active| !active.record.completed)
            {
                return Ok(Err(DriverError::new(
                    DriverErrorCode::NotReady,
                    "previous native command is still pending",
                )));
            }
            // Holding the state lock across the atomic write registers even an immediate reply.
            write_request(input, frame)?;
            let (response, receive) = oneshot::channel();
            let mut record = record.clone();
            record.written = true;
            shared.state.recent_request = Some(record.clone());
            shared.active = Some(Pending {
                earlier_commands: shared
                    .active
                    .as_ref()
                    .map_or(0, |active| active.earlier_commands + 1),
                record,
                result: None,
                response: Some(response),
            });
            Ok(Ok(receive))
        })
    });
    timeout_at(deadline, send)
        .await
        .map_err(|_| expired())?
        .map_err(|error| DriverError::new(DriverErrorCode::Transport, error.to_string()))?
}

async fn finish(
    inner: &Inner,
    record: &RequestRecord,
    frame: &[u8],
    deadline: Instant,
    mut pending: oneshot::Receiver<DriverResult<Value>>,
    caller: &mut oneshot::Sender<DriverResult<Value>>,
    admission: Admission,
) -> DriverResult<Value> {
    loop {
        match timeout_at(deadline, pending).await {
            Ok(Ok(Err(error)))
                if admission == Admission::Wait
                    && error.code == DriverErrorCode::Busy
                    && !error.accepted =>
            {
                let retry = async {
                    timeout_at(deadline, sleep(NATIVE_BUSY_RETRY))
                        .await
                        .map_err(|_| {
                            DriverError::new(
                                DriverErrorCode::Timeout,
                                "native Lua remained busy without accepting the request",
                            )
                        })?;
                    dispatch(inner, record, frame, deadline).await
                };
                pending = tokio::select! {
                    biased;
                    _ = caller.closed() => return Err(error),
                    result = retry => result?,
                };
            }
            Ok(Ok(result)) => return result,
            _ => {
                return expire(
                    inner,
                    record,
                    "native request result could not be confirmed before its deadline",
                );
            }
        }
    }
}

fn expire(inner: &Inner, record: &RequestRecord, message: &str) -> DriverResult<Value> {
    inner.change(|shared| {
        let Some(active) = shared
            .active
            .as_mut()
            .filter(|active| active.record.id == record.id)
        else {
            return Err(record.interrupted(DriverErrorCode::Timeout, message));
        };
        // Keep the frame until its native reply arrives or the next dispatch counts it.
        let result = active
            .result
            .clone()
            .unwrap_or_else(|| Err(active.record.interrupted(DriverErrorCode::Timeout, message)));
        active.deliver(result.clone());
        shared.state.recent_request = Some(active.record.clone());
        result
    })
}

async fn saving_shutdown(inner: &Inner) {
    let exited = inner.process.wait();
    tokio::pin!(exited);
    let control = inner.native_command.lock().await;
    loop {
        let reply = inner
            .process
            .with_writable_input(|input| {
                inner.change(|shared| {
                    write_request(input, b"c_shutdown()\n")?;
                    let (rejection, reply) = oneshot::channel();
                    shared.shutdown_rejected = Some(rejection);
                    Ok(reply)
                })
            })
            .await;
        let Ok(rejected) = reply else { break };
        tokio::select! {
            _ = &mut exited => return,
            result = rejected => if result.is_err() { break },
        }
        sleep(NATIVE_BUSY_RETRY).await;
    }
    drop(control);
    let _ = exited.await;
}

async fn stop_native(
    inner: &Arc<Inner>,
    mut deadlines: watch::Receiver<StopDeadlines>,
) -> DriverResult<ExitReport> {
    inner.change(|shared| {
        shared.stop_requested = true;
        shared.state.stopping = true;
        shared.state.ready = false;
    });
    if inner.snapshot().running {
        {
            let native = saving_shutdown(inner);
            tokio::pin!(native);
            loop {
                let at = *deadlines.borrow_and_update();
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(at.native) => break,
                    _ = &mut native => return inner.waited().await,
                    _ = deadlines.changed() => {},
                }
            }
        }
        loop {
            let at = *deadlines.borrow_and_update();
            inner.process.request_shutdown(at.terminate);
            tokio::select! {
                _ = inner.process.wait() => break,
                _ = deadlines.changed() => {},
            }
        }
    }
    inner.waited().await
}

struct Pump {
    inner: Arc<Inner>,
    events: Option<DriverEventSender>,
}

impl Pump {
    fn recorder(&self) -> Option<&crate::activity::Recorder> {
        self.events.as_ref()?.recorder.as_ref()
    }

    fn update_health(&self, state: &mut DriverState, health: Health) {
        if let Some(recorder) = self.recorder() {
            recorder.health(
                &state.shard,
                chrono::Utc::now().timestamp_millis(),
                state.health.as_ref().and_then(|h| h.capture.as_ref()),
                health.capture.as_ref(),
            );
        }
        state.health = Some(health);
    }

    fn frame_loss(&self, name: &str, invalid: &mut bool) {
        if !*invalid && let Some(recorder) = self.recorder() {
            recorder.loss(name, chrono::Utc::now().timestamp_millis());
        }
        *invalid = true;
    }

    fn publish(&self, payload_bytes: usize, payload: impl FnOnce() -> DriverEventKind) {
        let Some(sender) = &self.events else {
            return;
        };
        let (shard, nonce, generation) = {
            let state = self.inner.snapshots.borrow();
            (state.shard.clone(), state.nonce.clone(), state.generation)
        };
        let event = DriverEvent {
            id: Ulid::generate().to_string(),
            kind: payload(),
            shard,
            nonce,
            observed_timestamp_ns: crate::operation::timestamp(),
            generation,
        };
        let bytes = size_of::<DriverEvent>()
            + event.id.len()
            + event.shard.len()
            + event.nonce.len()
            + payload_bytes;
        if let DriverEventKind::Telemetry(game) = &event.kind {
            let log = sender.game_logs && !sender.events.is_closed();
            if let Some(recorder) = &sender.recorder
                && game.body.contributes_to_statistics()
            {
                if !log {
                    return recorder.observe(event, bytes);
                }
                recorder.observe(event.clone(), bytes);
            }
            if !log {
                return;
            }
        }
        let result = sender.events.try_send(event, bytes);
        if matches!(
            result,
            Err(bounded::TrySendError::Slots | bounded::TrySendError::Bytes)
        ) {
            sender.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    async fn run(self, mut output: ProcessOutput, finished: watch::Sender<bool>) {
        let inner = &self.inner;
        while let Some(event) = output.next_event().await {
            // Let pipe readers and pending commands run during bursts of CPU-heavy frames.
            tokio::task::consume_budget().await;
            let outcome = match event.kind {
                EventKind::Line(line) => handle_line(&self, event.stream, &line),
                EventKind::Oversized { mandatory: true } => {
                    Err(ControlFailureReason::Length
                        .error("mandatory frame exceeded its line limit"))
                }
                EventKind::Oversized { mandatory: false } => {
                    if event.stream == StreamKind::Reply {
                        inner.change(|shared| {
                            shared.state.reject_telemetry(
                                event.stream,
                                None,
                                RejectionReason::Length,
                                None,
                            );
                            self.frame_loss(&shared.state.shard, &mut shared.invalid_since_frame);
                        });
                    }
                    self.publish(32, || {
                        DriverEventKind::Diagnostic(json!({"error":"oversized_output"}))
                    });
                    Ok(())
                }
                EventKind::ReadError(error) => Err(ControlFailureReason::Transport.error(error)),
            };
            if let Err(error) = outcome {
                self.publish(error.message.len() + 64, || {
                    DriverEventKind::Diagnostic(
                        json!({"error": error.message, "reason": error.reason}),
                    )
                });
                inner.fail(error);
            }
        }
        let report = inner.process.wait().await;
        inner.change(|shared| {
            shared.state.running = false;
            shared.state.ready = false;
            match &report {
                Ok(report) => {
                    shared.state.exit = Some(report.into());
                }
                Err(error) => {
                    shared.state.failure.get_or_insert_with(|| {
                        ControlFailureReason::Transport.error(error.to_string())
                    });
                }
            }
            if let Some(mut active) = shared.active.take() {
                let result = active.result.take().unwrap_or_else(|| {
                    Err(active.record.interrupted(
                        DriverErrorCode::NotReady,
                        "game exited before command completion",
                    ))
                });
                active.deliver(result);
                shared.state.recent_request = Some(active.record);
            }
        });
        if let Some(recorder) = self.recorder() {
            let state = inner.snapshot();
            let clean = state.failure.is_none()
                && state.exit.as_ref().is_some_and(ExitSummary::is_clean)
                && !inner.process.telemetry_tail_dropped();
            recorder.exit(&state.shard, clean).await;
        }
        // The remaining exit fields are bounded counters, flags, timestamps and identifiers.
        let bytes = 1024
            + report
                .as_ref()
                .ok()
                .and_then(|report| report.protocol_error.as_ref())
                .map_or(0, String::len);
        self.publish(bytes, || {
            let state = inner.snapshots.borrow();
            DriverEventKind::Lifecycle(json!({
                "event":"process_exited", "process_id":state.process_id, "exit":state.exit,
                "control_error":state.failure.as_ref().map(|error| error.code),
                "native_diagnostics":state.native_diagnostics,
            }))
        });
        drop(self.events);
        finished.send_replace(true);
    }
}

fn telemetry(pump: &Pump, payload: &[u8]) {
    let inner = &pump.inner;
    let record = crate::events::parse_frame(payload);
    let mut shared = inner.shared.lock().expect("driver state lock");
    let Shared {
        state,
        invalid_since_frame,
        lost_generation,
        ..
    } = &mut *shared;
    let record = match record {
        Err(error) => Err((error.reason, error.position)),
        Ok(record) if record.nonce != state.nonce => Err((RejectionReason::Nonce, None)),
        Ok(record) if Some(record.generation.0) != state.generation => {
            // Bootstrap can overtake queued events. Report the gap without resetting the new roster.
            let generation = record.generation.0;
            if state.generation.is_some_and(|current| generation < current)
                && record.body.contributes_to_statistics()
                && *lost_generation != Some(generation)
                && let Some(recorder) = pump.recorder()
            {
                recorder.late_event(&state.shard, chrono::Utc::now().timestamp_millis());
                *lost_generation = Some(generation);
            }
            Err((RejectionReason::Generation, None))
        }
        Ok(record) if record.seq.0 <= state.telemetry_sequence => {
            Err((RejectionReason::Sequence, None))
        }
        Ok(record) => Ok(record),
    };
    let accepted = match record {
        Ok(record) => {
            let missed = record.seq.0 - state.telemetry_sequence - 1;
            // An invalid frame and the following sequence jump describe the same loss.
            if missed > 0 {
                pump.frame_loss(&state.shard, invalid_since_frame);
            }
            *invalid_since_frame = false;
            state.telemetry_gaps += missed;
            state.telemetry_sequence = record.seq.0;
            Some(record)
        }
        Err((reason, position)) => {
            state.reject_telemetry(StreamKind::Reply, Some(payload.len()), reason, position);
            if !matches!(
                reason,
                RejectionReason::Generation | RejectionReason::Sequence | RejectionReason::Nonce
            ) {
                pump.frame_loss(&state.shard, invalid_since_frame);
            }
            None
        }
    };
    inner.snapshots.send_if_modified(|snapshot| {
        let changed = snapshot.telemetry_gaps != state.telemetry_gaps
            || snapshot.invalid_telemetry != state.invalid_telemetry
            || snapshot.stale_telemetry != state.stale_telemetry;
        snapshot.telemetry_sequence = state.telemetry_sequence;
        snapshot.telemetry_gaps = state.telemetry_gaps;
        snapshot.invalid_telemetry = state.invalid_telemetry;
        snapshot.stale_telemetry = state.stale_telemetry;
        if changed {
            snapshot.telemetry_rejections = state.telemetry_rejections.clone();
            snapshot.last_telemetry_rejection = state.last_telemetry_rejection.clone();
        }
        changed
    });
    drop(shared);
    if let Some(record) = accepted {
        pump.publish(payload.len(), || {
            DriverEventKind::Telemetry(Box::new(record))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_control_is_validated_before_replacing_lua_options() {
        use std::fs;
        let root = tempfile::tempdir().unwrap();
        let shard = root.path().join("Master");
        fs::create_dir(&shard).unwrap();
        fs::write(shard.join("server.ini"), "").unwrap();
        let lock = RoomLock::try_acquire(root.path()).unwrap();
        let path = shard.join("dst_server_driver.json");
        let save = |control| {
            DriverOptions {
                control,
                ..Default::default()
            }
            .save(&lock, ["Master"])
        };
        let read = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
        save(DriverControl::CaptureGeneration).unwrap();
        assert_eq!(
            read()["driver"]["control"],
            json!({"capture_generation":true})
        );

        let catalog = |session_id| {
            DriverControl::Recovery(RecoveryRequest::Catalog {
                session_id: Some(session_id),
            })
        };
        save(catalog("S".into())).unwrap();
        let options = read();
        assert_eq!(
            options["driver"]["control"],
            json!({"recovery":{"mode":"catalog","session_id":"S"}})
        );
        for session in [String::new(), "x".repeat(129), "a\0b".into(), "a\nb".into()] {
            assert!(save(catalog(session)).is_err());
        }
        for (snapshot_id, world_file) in [
            (0, "world".into()),
            (crate::model::MAX_SAFE_INTEGER + 1, "world".into()),
            (2, String::new()),
            (2, "world\r".into()),
            (2, "x".repeat(4097)),
        ] {
            let request = RecoveryRequest::Apply {
                target: SavedShard {
                    session_id: "S".into(),
                    snapshot_id: 1,
                    world_file: "session/S/0000000001".into(),
                },
                original: Some(OriginalSnapshot {
                    snapshot_id,
                    world_file,
                }),
            };
            assert!(save(DriverControl::Recovery(request)).is_err());
        }
        assert_eq!(read(), options);
    }

    fn play(nonce: &str, generation: u64, seq: u64) -> Value {
        json!({
            "nonce":nonce, "generation":generation, "session_id":null, "seq":seq,
            "event":"dst.world.state_changed", "tick":1, "monotonic_ms":1, "cycle":null,
            "data":{"name":"cycles","value":1}
        })
    }

    #[tokio::test]
    async fn queued_frames_keep_their_generation_when_bootstrap_overtakes_play() {
        let nonce = Ulid::generate().to_string();
        let mut frames = String::new();
        for (prefix, value) in [
            ("DST_DRIVER", json!({"nonce":nonce,"generation":1})),
            ("DST_OTEL", play(&nonce, 1, 1)),
            ("DST_DRIVER", json!({"nonce":nonce,"generation":2})),
            (
                "DST_CONTROL",
                json!({"nonce":nonce,"generation":1,"event":"world_load_failed"}),
            ),
            ("DST_OTEL", play(&nonce, 2, 1)),
        ] {
            use std::fmt::Write;
            writeln!(frames, "{prefix}|{value}").unwrap();
        }
        let (process, output) = GameProcess::spawn(ProcessSpec {
            program: "python3".into(),
            args: vec![
                "-c".into(),
                "import os, sys; os.write(4, sys.argv[1].encode())".into(),
                frames.into(),
            ],
            cwd: std::env::temp_dir(),
        })
        .unwrap();
        // Both queues contain their complete input before the pump can read either one.
        assert!(process.wait().await.unwrap().output_drained);
        let (sender, mut events) = DriverEvents::channel();
        let driver = Driver::start_pump(process, output, nonce, "Master".into(), Some(sender));
        driver.wait().await.unwrap();
        let state = driver.snapshot();
        assert_eq!(state.telemetry_rejections[&RejectionReason::Generation], 1);
        assert_eq!((state.telemetry_sequence, state.telemetry_gaps), (1, 0));
        assert_eq!(state.control_count, 0);
        assert!(state.last_control.is_none() && state.load_failure.is_none());
        let play = events.recv().await.unwrap();
        assert!(matches!(play.kind, DriverEventKind::Telemetry(_)));
        assert_eq!(play.generation, Some(2));
        assert_eq!(json!(&play)["data"]["generation"], 2);
        assert_eq!(
            json!(events.recv().await.unwrap())["data"]["event"],
            "process_exited"
        );
        assert!(events.recv().await.is_none());
    }

    async fn recording_pump(nonce: &str) -> (tempfile::TempDir, Driver, Pump, DriverEvents) {
        let driver = Driver::attach(
            ProcessSpec {
                program: "python3".into(),
                args: vec!["-c".into(), "import time; time.sleep(60)".into()],
                cwd: std::env::temp_dir(),
            },
            nonce.into(),
            "Master".into(),
            None,
        )
        .unwrap();
        let inner = &driver.handle.inner;
        inner.change(|shared| shared.state.generation = Some(1));
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("001");
        std::fs::create_dir(&directory).unwrap();
        let room = RoomReader::open(directory).unwrap();
        let (mut sender, events) = DriverEvents::channel();
        sender.recorder = crate::activity::Recorder::start(&room, true).await;
        let pump = Pump {
            inner: inner.clone(),
            events: Some(sender),
        };
        (root, driver, pump, events)
    }

    #[tokio::test]
    async fn reload_marks_a_gap_even_when_bootstrap_overtakes_player_events() {
        for queued in [false, true] {
            let nonce = Ulid::generate().to_string();
            let (root, driver, pump, _) = recording_pump(&nonce).await;
            let mut loaded = play(&nonce, 1, 1);
            loaded["event"] = json!("dst.player.loaded");
            loaded["data"] = json!({
                "player":{"userid":"KU_test","guid":17,"prefab":"wilson"},
                "is_ghost":false,"age_seconds":null
            });
            let send = || telemetry(&pump, &serde_json::to_vec(&loaded).unwrap());
            if !queued {
                send()
            }
            let bootstrap = json!({"nonce":nonce,"generation":2});
            handle_line(
                &pump,
                StreamKind::Reply,
                format!("DST_DRIVER|{bootstrap}").as_bytes(),
            )
            .unwrap();
            if queued {
                send()
            }
            let recorder = pump.recorder().unwrap();
            recorder.exit("Master", true).await;
            recorder.finish().await;
            let page = crate::LocalHost::new(root.path())
                .read_activity(1)
                .await
                .unwrap();
            let [gap] = &page.items[..] else {
                panic!("only the world change should interrupt the player");
            };
            assert!(
                matches!(&gap.data, crate::activity::ActivityData::Gap(g) if g.reason == "generation_changed")
            );
            driver.kill().await.unwrap();
        }
    }

    #[tokio::test]
    async fn telemetry_sequence_updates_do_not_wake_control_watchers() {
        let nonce = Ulid::generate().to_string();
        let (root, driver, pump, mut events) = recording_pump(&nonce).await;
        let mut states = driver.watch();
        let recorder = pump.recorder().unwrap();
        let send = |event: &Value| telemetry(&pump, &serde_json::to_vec(event).unwrap());
        let first = play(&nonce, 1, 1);
        send(&first);
        assert!(!states.has_changed().unwrap());
        assert_eq!(states.borrow().telemetry_sequence, 1);
        assert_eq!(json!(events.recv().await.unwrap())["data"], first);

        for (event, reason) in [
            (first, RejectionReason::Sequence),
            (
                play(&Ulid::generate().to_string(), 1, 2),
                RejectionReason::Nonce,
            ),
            (play(&nonce, 2, 1), RejectionReason::Generation),
        ] {
            send(&event);
            assert!(states.has_changed().unwrap());
            let state = states.borrow_and_update();
            assert_eq!(
                state.last_telemetry_rejection.as_ref().unwrap().reason,
                reason
            );
            assert_eq!(state.telemetry_sequence, 1);
        }

        let invalid = b"{invalid SECRET_TOKEN}";
        telemetry(&pump, invalid);
        assert!(states.has_changed().unwrap());
        {
            let state = states.borrow_and_update();
            let rejection = state.last_telemetry_rejection.as_ref().unwrap();
            assert_eq!(rejection.reason, RejectionReason::JsonSyntax);
            assert_eq!(rejection.bytes, Some(invalid.len()));
            assert_eq!(rejection.source, StreamKind::Reply);
            assert!(
                !serde_json::to_string(rejection)
                    .unwrap()
                    .contains("SECRET_TOKEN")
            );
            assert_eq!((state.invalid_telemetry, state.stale_telemetry), (2, 2));
        }

        let after_gap = play(&nonce, 1, 3);
        send(&after_gap);
        assert!(states.has_changed().unwrap());
        assert_eq!(states.borrow_and_update().telemetry_gaps, 1);
        assert_eq!(json!(events.recv().await.unwrap())["data"], after_gap);

        let next = play(&nonce, 1, 4);
        let limit = crate::events::MAX_EVENT_BYTES;
        let frame = format!("DST_OTEL|{:limit$}", next.to_string());
        handle_line(&pump, StreamKind::Reply, format!("{frame}\r\n").as_bytes()).unwrap();
        assert_eq!(
            states
                .borrow_and_update()
                .last_telemetry_rejection
                .as_ref()
                .unwrap()
                .reason,
            RejectionReason::Length
        );
        handle_line(&pump, StreamKind::Reply, format!("{frame}\n").as_bytes()).unwrap();
        assert!(!states.has_changed().unwrap());
        assert_eq!(json!(events.recv().await.unwrap())["data"], next);
        assert_eq!(driver.snapshot().telemetry_sequence, 4);
        drop(events);
        let mut caught = play(&nonce, 1, 5);
        caught["event"] = json!("dst.player.fished");
        caught["data"] = json!({
            "method":"inland", "fish":"fish", "products":{"fish":1},
            "player":{"userid":"KU_test","guid":17,"prefab":"wilson"}
        });
        send(&caught);
        recorder.finish().await;
        let page = crate::LocalHost::new(root.path())
            .read_activity(1)
            .await
            .unwrap();
        use crate::activity::ActivityKind;
        assert_eq!(
            page.items.iter().map(|r| r.kind()).collect::<Vec<_>>(),
            [ActivityKind::Gap, ActivityKind::Gap, ActivityKind::Fish]
        );
        driver.kill().await.unwrap();
    }
}

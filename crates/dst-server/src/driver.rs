//! Persistent shard control. Caller cancellation never replays or cancels a command.

use crate::{
    configuration::Cluster,
    process::{ExitReport, GameProcess},
};
use anyhow::Result as SetupResult;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::VecDeque,
    ffi::OsString,
    path::Path,
    sync::{Arc, Mutex, atomic::AtomicU64},
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};

pub const DEFAULT_ACTIONS: &[&str] = &[
    "ACTIVATE",
    "ADDFUEL",
    "ATTACK",
    "BUILD",
    "CASTAOE",
    "CASTSPELL",
    "CHOP",
    "CONSTRUCT",
    "COOK",
    "DEPLOY",
    "DIG",
    "EXTINGUISH",
    "FERTILIZE",
    "FISH",
    "FISH_OCEAN",
    "GIVE",
    "GIVETOPLAYER",
    "HAMMER",
    "HARVEST",
    "HEAL",
    "LIGHT",
    "MIGRATE",
    "MINE",
    "MURDER",
    "PICK",
    "PICKUP",
    "PLANT",
    "REPAIR",
    "REVIVE_CORPSE",
    "TELEPORT",
    "UNLOCK",
    "UPGRADE",
];

#[derive(Clone, Debug)]
pub struct DriverOptions {
    pub profile: String,
    pub actions: Vec<String>,
    /// Native save observation and, optionally, a fixed pre-load recovery target.
    pub control: Value,
    pub extra_args: Vec<OsString>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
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

#[derive(Clone, Debug, Serialize)]
pub struct DriverError {
    pub code: DriverErrorCode,
    pub message: String,
    pub request_id: Option<String>,
    pub written: bool,
    pub accepted: bool,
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
    pub result: Option<Value>,
    pub error: Option<DriverError>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DriverState {
    pub shard: String,
    pub pid: u32,
    pub nonce: String,
    pub generation: Option<u64>,
    pub generation_changes: u64,
    pub native_ready: bool,
    pub ready: bool,
    pub running: bool,
    pub stopping: bool,
    /// Exit code or negative terminating signal; None until an exit is observed.
    pub returncode: Option<i32>,
    pub forced: bool,
    pub output_drained: bool,
    pub load_failure: Option<Value>,
    pub session_id: Option<String>,
    pub health: Option<Value>,
    pub runtime: Option<Value>,
    pub last_native_save: Option<Value>,
    pub last_control: Option<Value>,
    /// Required evidence is retained before optional subscriber delivery.
    pub control_records: VecDeque<Value>,
    pub failure: Option<String>,
    pub telemetry_sequence: u64,
    pub telemetry_gaps: u64,
    pub invalid_telemetry: u64,
    pub stale_telemetry: u64,
    pub unmatched_replies: u64,
    pub recent_request: Option<RequestRecord>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverEventKind {
    Lifecycle,
    Control,
    Telemetry,
    Log,
    Diagnostic,
}

#[derive(Clone, Debug, Serialize)]
pub struct DriverEvent {
    pub kind: DriverEventKind,
    pub shard: String,
    pub nonce: String,
    pub observed_timestamp_ns: u64,
    pub generation: Option<u64>,
    pub data: Value,
}

struct QueuedEvent {
    event: Arc<DriverEvent>,
    _bytes: OwnedSemaphorePermit,
}

pub struct Subscription {
    events: mpsc::Receiver<QueuedEvent>,
    dropped: Arc<AtomicU64>,
}

struct Subscriber {
    events: mpsc::Sender<QueuedEvent>,
    bytes: Arc<Semaphore>,
    dropped: Arc<AtomicU64>,
}

struct Pending {
    record: RequestRecord,
    result: Option<DriverResult<Value>>,
    response: Option<oneshot::Sender<DriverResult<Value>>>,
    synchronized: bool,
}

struct Shared {
    state: DriverState,
    stop_requested: bool,
    // Only one native command may be awaiting its uncorrelated Done/Busy marker.
    active: Option<Pending>,
}

type StopCompletion = Option<DriverResult<ExitReport>>;

struct StopState {
    before: Option<DriverState>,
    completion: watch::Receiver<StopCompletion>,
}

struct Inner {
    process: Arc<GameProcess>,
    shared: Mutex<Shared>,
    snapshots: watch::Sender<DriverState>,
    native_command: AsyncMutex<()>,
    slots: Arc<Semaphore>,
    subscribers: Mutex<Vec<Subscriber>>,
    pump_finished: watch::Receiver<bool>,
    stop: Mutex<Option<StopState>>,
}

struct Handle {
    inner: Arc<Inner>,
}

#[derive(Clone)]
pub struct Driver {
    handle: Arc<Handle>,
}

impl Driver {
    pub fn spawn(
        cluster: &Cluster,
        executable: &Path,
        shard: &str,
        options: DriverOptions,
    ) -> SetupResult<Self> {
        todo!()
    }

    pub async fn request(
        &self,
        method: &str,
        arguments: Value,
        duration: Duration,
    ) -> DriverResult<Value> {
        todo!()
    }

    pub async fn stop(&self, grace: Duration) -> DriverResult<ExitReport> {
        todo!()
    }
}

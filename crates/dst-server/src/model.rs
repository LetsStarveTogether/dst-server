//! Public SDK values shared by native callers, the Agent, RPC and Python.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;

pub const MAX_SOURCE_BYTES: usize = 3072;

pub const COMMAND_TIMEOUT: f64 = 120.0;

pub const START_TIMEOUT: f64 = 900.0;

pub const SAVE_TIMEOUT: f64 = 300.0;

pub const RELOAD_TIMEOUT: f64 = 900.0;

pub const STOP_TIMEOUT: f64 = 120.0;

pub const OUTPUT_DRAIN_TIMEOUT: f64 = 30.0;

pub const RESTART_TIMEOUT: f64 = 1200.0;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Invalid,
    NotReady,
    Busy,
    Unsupported,
    NotFound,
    Conflict,
    PartialFailure,
    Unknown,
    Transport,
    Timeout,
    Overflow,
    StaleReference,
    Lua,
    Protocol,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default)]
    pub details: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Room,
    Shard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "scope",
    content = "shard",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Target {
    Room,
    Shard(String),
}

const ROOM: &[Scope] = &[Scope::Room];

const SHARD: &[Scope] = &[Scope::Shard];

const BOTH: &[Scope] = &[Scope::Room, Scope::Shard];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Countdown {
    pub template: String,
    #[serde(default = "notice_delay")]
    pub delay: f64,
    #[serde(default = "notice_interval")]
    pub interval: f64,
    #[serde(default)]
    pub parameters: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy)]
pub struct Method {
    pub name: &'static str,
    pub mutation: bool,
    pub scopes: &'static [Scope],
    pub default_timeout: f64,
    arguments: &'static [(&'static str, &'static str, &'static str)],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MethodDescription {
    pub name: String,
    pub mutation: bool,
    pub scopes: Vec<Scope>,
    pub default_timeout: f64,
    pub arguments_schema: Value,
}

macro_rules! requests {
    ($($variant:ident { $($(#[$attribute:meta])* $field:ident: $kind:ty),* $(,)? }
        => ($name:literal, $mutation:expr, $scopes:expr, $timeout:expr)),* $(,)?) => {
        #[derive(Debug, Clone, PartialEq, Serialize)]
        #[serde(tag = "method", content = "arguments", rename_all = "snake_case")]
        pub enum Request {
            $(#[serde(rename = $name)]
            $variant { $($(#[$attribute])* $field: $kind),* }),*
        }
    };
}

requests! {
    Status {} => ("status", false, BOTH, COMMAND_TIMEOUT),
    Start {} => ("start", true, BOTH, START_TIMEOUT),
    Stop { #[serde(default = "shutdown_notice")] notice: Option<Countdown> }
        => ("stop", true, BOTH, 220.0),
    Restart { #[serde(default = "restart_notice")] notice: Option<Countdown> }
        => ("restart", true, BOTH, RESTART_TIMEOUT),
    Kill {} => ("kill", true, BOTH, STOP_TIMEOUT + OUTPUT_DRAIN_TIMEOUT),
    UpdateMods {
        #[serde(default)] restart: bool,
        #[serde(default = "mod_notice")] notice: Option<Countdown>,
    } => ("update_mods", true, ROOM, 7200.0),
    ReadConfiguration {} => ("read_configuration", false, ROOM, COMMAND_TIMEOUT),
    Configure { configuration: Value, #[serde(default)] replace_permissions: bool }
        => ("configure", true, ROOM, COMMAND_TIMEOUT),
    SetPolicy { policy: Value } => ("set_policy", true, ROOM, COMMAND_TIMEOUT),
    ExportArchive {
        #[serde(default = "empty_arguments")] options: Value,
        #[serde(default = "compression_level")] compression_level: u64,
    } => ("export_archive", true, ROOM, 7200.0),
    ReleaseArchive { artifact_id: String } => ("release_archive", true, ROOM, COMMAND_TIMEOUT),
    Execute { source: String } => ("execute", true, SHARD, COMMAND_TIMEOUT),
    ExecuteJson { source: String } => ("execute_json", true, SHARD, COMMAND_TIMEOUT),
    Evaluate { source: String } => ("evaluate", true, SHARD, COMMAND_TIMEOUT),
    ExecuteAll { source: String } => ("execute_all", true, ROOM, COMMAND_TIMEOUT),
    Announce {
        message: String,
        #[serde(default = "one")] count: u64,
        #[serde(default = "notice_interval")] interval: f64,
    } => ("announce", true, ROOM, COMMAND_TIMEOUT),
    Save {} => ("save", true, ROOM, SAVE_TIMEOUT),
    Pause { paused: bool } => ("pause", true, BOTH, COMMAND_TIMEOUT),
    Reset {} => ("reset", true, ROOM, RELOAD_TIMEOUT),
    Rollback { #[serde(default = "one")] count: u64 }
        => ("rollback", true, ROOM, RELOAD_TIMEOUT),
    Regenerate {
        #[serde(default)] expected_session_id: Option<String>,
        #[serde(default)] require_empty: Option<bool>,
    } => ("regenerate", true, ROOM, RELOAD_TIMEOUT),
    RegenerateShard { #[serde(default = "yes")] preserve_settings: bool }
        => ("regenerate_shard", true, SHARD, RELOAD_TIMEOUT),
    Snapshots {
        #[serde(default = "hundred")] limit: u64,
        #[serde(default)] before: Option<u64>,
    } => ("list_snapshots", false, BOTH, COMMAND_TIMEOUT),
    RollbackToDay { day: u64 } => ("rollback_to_day", true, ROOM, RELOAD_TIMEOUT),
    RollbackToSnapshot { session_id: String, snapshot_id: u64 }
        => ("rollback_to_snapshot", true, ROOM, RELOAD_TIMEOUT),
    Health {} => ("health", false, BOTH, COMMAND_TIMEOUT),
    Presence {} => ("presence", false, BOTH, COMMAND_TIMEOUT),
    Room {} => ("room", false, SHARD, COMMAND_TIMEOUT),
    World {} => ("world", false, SHARD, COMMAND_TIMEOUT),
    Runtime {} => ("runtime", false, SHARD, COMMAND_TIMEOUT),
    Mods {} => ("mods", false, BOTH, COMMAND_TIMEOUT),
    ConnectedShards {} => ("connected_shards", false, SHARD, COMMAND_TIMEOUT),
    ListPlayers {} => ("list_players", false, BOTH, COMMAND_TIMEOUT),
    GetPlayer { userid: String } => ("get_player", false, BOTH, COMMAND_TIMEOUT),
    Inventory { userid: String } => ("inventory", false, BOTH, COMMAND_TIMEOUT),
    Kick { userid: String } => ("kick", true, BOTH, COMMAND_TIMEOUT),
    Ban { userid: String, #[serde(default)] seconds: Option<u64> }
        => ("ban", true, BOTH, COMMAND_TIMEOUT),
    Blocklist {} => ("blocklist", false, BOTH, COMMAND_TIMEOUT),
    IsBlocked { userid: String } => ("is_blocked", false, BOTH, COMMAND_TIMEOUT),
    Unban { userid: String } => ("unban", true, BOTH, COMMAND_TIMEOUT),
    IsAdmin { userid: String } => ("is_admin", false, BOTH, COMMAND_TIMEOUT),
    ReadPermissions {} => ("read_permissions", false, ROOM, COMMAND_TIMEOUT),
    SetAdmin { userid: String, #[serde(default)] remove: bool }
        => ("set_admin", true, ROOM, COMMAND_TIMEOUT),
    SetVitals {
        userid: String,
        #[serde(default)] health: Option<f64>,
        #[serde(default)] hunger: Option<f64>,
        #[serde(default)] sanity: Option<f64>,
        #[serde(default)] temperature: Option<f64>,
        #[serde(default)] moisture: Option<f64>,
    } => ("set_vitals", true, BOTH, COMMAND_TIMEOUT),
    KillPlayer { userid: String } => ("kill_player", true, BOTH, COMMAND_TIMEOUT),
    Revive { userid: String } => ("revive", true, BOTH, COMMAND_TIMEOUT),
    Despawn { userid: String } => ("despawn", true, BOTH, COMMAND_TIMEOUT),
    Migrate { userid: String, shard_id: String, #[serde(default = "one")] portal_id: u64 }
        => ("migrate", true, BOTH, RELOAD_TIMEOUT),
    Teleport { userid: String, x: f64, y: f64, z: f64 }
        => ("teleport", true, BOTH, COMMAND_TIMEOUT),
    Give { userid: String, item: String, #[serde(default = "one")] count: u64 }
        => ("give", true, BOTH, COMMAND_TIMEOUT),
    Remove { userid: String, item: String, #[serde(default = "one")] count: u64 }
        => ("remove", true, BOTH, COMMAND_TIMEOUT),
    IsWhitelisted { userid: String } => ("is_whitelisted", false, ROOM, COMMAND_TIMEOUT),
    Whitelist { userid: String } => ("whitelist", true, ROOM, COMMAND_TIMEOUT),
    Unwhitelist { userid: String } => ("unwhitelist", true, ROOM, COMMAND_TIMEOUT),
}

pub fn describe(scope: Scope) -> Vec<MethodDescription> {
    todo!()
}

/// `timeout` limits the caller's wait; an accepted mutation continues in the Agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "UncheckedEnvelope")]
pub struct Envelope {
    pub target: Target,
    pub request: Request,
    pub timeout: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UncheckedEnvelope {
    target: Target,
    request: Request,
    #[serde(default)]
    timeout: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome<T> {
    Success { value: T },
    Failure { error: Error },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardResult<T = Value> {
    pub shard: String,
    pub result: Outcome<T>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationStatus {
    pub id: String,
    pub method: String,
    pub target: Target,
    pub started_at_ns: u64,
    pub completed_at_ns: Option<u64>,
    pub result: Option<Outcome<Value>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationHistory {
    pub current: Option<OperationStatus>,
    pub last: Option<OperationStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionIdentity {
    pub session_id: String,
    /// The process driver's nonce; Lua generation alone can restart at zero.
    pub process_id: String,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityRef {
    pub shard: String,
    pub identity: SessionIdentity,
    pub guid: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Stopped,
    Preparing,
    Starting,
    Running,
    Stopping,
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Readiness {
    pub process_running: bool,
    pub world_loaded: bool,
    pub control_ready: bool,
    pub missing_shards: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardStatus {
    pub name: String,
    pub is_master: bool,
    pub phase: Phase,
    pub pid: Option<u32>,
    pub identity: Option<SessionIdentity>,
    pub readiness: Readiness,
    pub error: Option<Error>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomStatus {
    pub phase: Phase,
    pub master: String,
    pub shards: Vec<ShardStatus>,
    pub operations: OperationHistory,
    pub error: Option<Error>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerState {
    Loading,
    Active,
    Migrating,
    Disconnected,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayerLocation {
    pub userid: String,
    pub shard: Option<String>,
    pub identity: Option<SessionIdentity>,
    pub state: PlayerState,
    pub player: Value,
}

/// Emitted only after the matching final native save callback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedSnapshot {
    pub identity: SessionIdentity,
    pub snapshot_id: u64,
    pub save_id: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveResult {
    pub shards: Vec<ShardResult<SavedSnapshot>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardStopped {
    /// Exit status, or the negative signal number for signal termination.
    pub returncode: Option<i32>,
    pub forced: bool,
    pub output_drained: bool,
    pub saved_snapshot: Option<SavedSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopResult {
    pub shards: Vec<ShardResult<ShardStopped>>,
}

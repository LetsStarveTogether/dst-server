//! Build, run and observe Don't Starve Together worlds.
//!
//! Use [config] and [maps] without a running game, [management] for managed
//! servers and [client] to control a running Agent. [runtime] is for embedding.

pub use client::AgentClient;
pub use config::ClusterConfig;
pub use http::{Proxy, set_default_proxy};
pub use klei::KleiClient;
pub use management::{LocalHost, Manager, RemoteHost, RoomId, RoomSpec};
pub use model::{Error, ErrorCode, Outcome, Result};
pub use steam::SteamClient;

pub use dst_assets as assets;

pub mod activity;
pub mod archive;
pub mod client;
pub mod config;
pub mod events;
pub mod history;
pub mod klei;
pub mod logs;
pub mod management;
pub mod maps;
pub mod rooms;
pub mod saves;
pub mod steam;

/// Advanced interfaces for embedding the game process or running an Agent.
#[path = "."]
pub mod runtime {
    pub use crate::configuration::{Cluster, Shard, discover};
    pub use crate::process::{
        ExitReport, ExitSummary, NativeDiagnostic, NativeDiagnosticKind, NativeDiagnostics,
        OutputStats, ProcessSpec, StreamKind as ProcessStreamKind,
    };
    pub use crate::recovery::{
        ControlFailure, ControlFailureReason, FailedFiles, FailedLoad, Failure, FailureCause,
        FailureRecord, FailureStage, FailureTrigger, FailureTriggerKind, FixedTarget, RecordedLoad,
        RecoveryErrorReason, RecoveryState, SavedRoom, SavedShard, ShardCause, ShardFailure,
        ShardPlan,
    };
    pub use room::Room as RoomRuntime;
    pub mod agent;
    pub mod deployment;
    pub mod driver;
    pub mod files;
    pub mod host;
    pub mod model;
    pub mod mods;
    pub mod observability;
    pub mod policy;
    pub mod remote;
    pub mod room;
    pub mod rpc;
    pub mod settings;
    pub mod status;
    pub mod telemetry;
    pub mod worldgen;
    pub mod worldgen_batch;
}

/// Offline tools for inspecting Lua, building script bundles and generating annotations.
#[path = "."]
pub mod tools {
    pub use crate::cli::main as run_cli;
    pub mod annotations;
    pub mod lua;
    pub mod probe;
    pub mod scripts;
}

use runtime::{
    agent, deployment, driver, files, host, model, mods, observability, policy, remote, room, rpc,
    settings, status, telemetry, worldgen, worldgen_batch,
};
use tools::{annotations, lua, probe, scripts};

mod batch;
mod bounded;
mod cli;
mod configuration;
mod http;
mod operation;
mod output;
mod permissions;
mod preloader;
mod process;
mod recovery;
#[cfg(test)]
pub(crate) mod test_support;
mod validation;

macro_rules! schemas {
    ($($name:ident),* $(,)?) => {
        $(
            #[allow(clippy::all, dead_code)]
            pub(crate) mod $name {
                include!(concat!(env!("OUT_DIR"), "/", stringify!($name), ".rs"));
            }
        )*
    };
}

schemas!(
    room_capnp,
    room_rpc_capnp,
    room_reply_capnp,
    game_reply_capnp,
    host_capnp,
    host_error_capnp,
    host_control_capnp,
    host_stats_capnp,
    host_status_capnp,
    host_info_capnp,
    host_history_capnp,
);

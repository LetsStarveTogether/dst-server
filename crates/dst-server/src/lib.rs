//! Build, run and observe Don't Starve Together worlds.
//!
//! Use [config] and [maps] without a running game, [management] for managed
//! servers and [client] to control a running Agent. [runtime] is for embedding.

pub use client::AgentClient;
pub use config::ClusterConfig;
pub use klei::KleiClient;
pub use management::{LocalHost, Manager, RemoteHost, RoomId, RoomSpec};
pub use model::{Error, ErrorCode, Outcome, Result};
pub use steam::SteamClient;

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
    pub use crate::process::{OutputStats, ProcessSpec, StreamKind as ProcessStreamKind};
    pub use crate::recovery::{
        ClosedReason, ControlFailure, ControlFailureReason, FailedLoad, Failure, FailureCause,
        FailureRecord, FailureStage, FailureTrigger, FailureTriggerKind, LegacyRecovery,
        RecordedLoad, RecoveryErrorReason, RecoveryState, ShardCause, ShardFailure,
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
#[cfg(test)]
#[path = "../build_metadata.rs"]
mod build_metadata;
mod cli;
mod configuration;
mod operation;
mod output;
mod permissions;
mod preloader;
mod process;
mod recovery;
#[cfg(test)]
pub(crate) mod test_support;
mod validation;

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

pub(crate) fn http_endpoint(endpoint: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(endpoint)
        .map_err(|_| Error::invalid("endpoint", "endpoint must be an absolute HTTP URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::invalid(
            "endpoint",
            "endpoint must be an HTTP URL without embedded credentials or fragments",
        ));
    }
    Ok(url)
}

pub(crate) async fn read_http_body<E>(
    mut response: reqwest::Response,
    limit: usize,
    on_transport: impl Fn(reqwest::Error) -> E,
    on_too_large: impl FnOnce() -> E,
) -> std::result::Result<Vec<u8>, E> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(on_too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(&on_transport)? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(on_too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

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

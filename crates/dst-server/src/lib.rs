//! Native building blocks for the DST room agent.

pub mod agent;
pub mod annotations;
pub mod archive;
mod batch;
mod bounded;
#[cfg(test)]
#[path = "../build_metadata.rs"]
mod build_metadata;
pub mod cli;
pub mod configuration;
pub mod deployment;
pub mod driver;
pub mod events;
pub mod external;
pub mod files;
pub mod host;
pub mod host_operations;
pub mod logs;
pub mod lua;
pub mod maps;
pub mod model;
pub mod mods;
pub mod observability;
mod operation;
mod permissions;
pub mod policy;
pub mod preloader;
pub mod probe;
pub mod process;
pub mod recovery;
pub mod room;
pub mod rooms;
pub mod rpc;
mod saves;
pub mod scripts;
pub mod settings;
mod status;
pub mod steam;
pub mod telemetry;
#[cfg(test)]
pub(crate) mod test_support;
pub mod validation;
pub mod worldgen;
pub mod worldgen_batch;

#[allow(clippy::all, dead_code)]
pub(crate) mod room_capnp {
    include!(concat!(env!("OUT_DIR"), "/room_capnp.rs"));
}

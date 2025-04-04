//! Read native INI topology without evaluating world or Mod configuration.

use anyhow::Result;
use serde::Serialize;
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

/// A validated room topology. Credentials are deliberately not retained.
#[derive(Clone, Debug, Serialize)]
pub struct Cluster {
    pub directory: PathBuf,
    /// The master comes first; other shards are sorted by directory name.
    pub shards: Vec<Shard>,
    pub shard_enabled: bool,
    pub master_port: u16,
}

#[derive(Clone, Debug, Serialize)]
pub struct Shard {
    pub name: String,
    pub master: bool,
    /// An omitted secondary ID is assigned by the native game.
    pub id: Option<u32>,
    pub server_port: u16,
    pub master_server_port: u16,
    pub master_ip: Option<String>,
    pub bind_ip: Ipv4Addr,
}

/// Discover every immediate shard directory containing `server.ini`.
///
/// Discovery never loads tokens, saves, world overrides or Lua programs.
/// INI diagnostics identify a file and line without echoing configuration values.
pub fn discover(directory: impl AsRef<Path>) -> Result<Cluster> {
    todo!()
}

pub(crate) struct Ini {
    path: PathBuf,
    values: BTreeMap<(String, String), String>,
}

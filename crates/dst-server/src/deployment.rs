//! Single-container Quadlets and durable UDP publication allocation.

use crate::settings::ClusterConfig;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};

pub const DEFAULT_IMAGE: &str = "quay.io/wh2099/dst-server:latest";

pub const PUBLISHED_PORTS_ENV: &str = "DST_SERVER_PUBLISHED_PORTS";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Udp,
    Tcp,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortMapping {
    pub host: u16,
    pub container: u16,
    #[serde(default)]
    pub protocol: Protocol,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeploymentOptions {
    pub image: String,
    pub environment: BTreeMap<String, String>,
    pub volume_idmap: Option<String>,
    pub userns: Option<String>,
    pub start_on_boot: bool,
    pub ports: Vec<PortMapping>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContainerUnit {
    pub name: String,
    pub cluster: PathBuf,
    pub options: DeploymentOptions,
    pub published_game_ports: BTreeMap<String, u16>,
}

impl ContainerUnit {
    pub fn for_cluster(
        name: &str,
        cluster: impl AsRef<Path>,
        configuration: &ClusterConfig,
        options: DeploymentOptions,
    ) -> Result<Self> {
        todo!()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reservation {
    mappings: Vec<PortMapping>,
    held: BTreeSet<u16>,
}

/// The flock stays held through reservation, native unit replacement and finalization.
/// Interrupted publication retains both old and new claims; retry safely releases the old claims.
pub struct PortAllocation {
    path: PathBuf,
    _lock: File,
    owner_pid: u32,
    reservations: BTreeMap<u16, Reservation>,
    room: u16,
    pub mappings: Vec<PortMapping>,
}

impl PortAllocation {
    pub fn reserve(
        root: impl AsRef<Path>,
        quadlets: impl AsRef<Path>,
        room: u16,
        configuration: &ClusterConfig,
        requested: &[PortMapping],
        pool: std::ops::RangeInclusive<u16>,
    ) -> Result<Self> {
        todo!()
    }
}

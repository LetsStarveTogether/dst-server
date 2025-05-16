//! Numbered native rooms, gameplay templates and validated configuration edits.

use crate::{
    deployment::DeploymentOptions,
    policy::Policy,
    settings::{self, ClusterConfig, ClusterSettings},
};
use anyhow::Result;
use serde::Serialize;
use std::path::PathBuf;

pub const MAX_ROOM_SLOT: u16 = 299;

#[derive(Clone, Debug, Serialize)]
pub struct Room {
    pub number: u16,
    pub template: Option<String>,
    #[serde(serialize_with = "serialize_cluster")]
    pub cluster: ClusterConfig,
    pub deployment: DeploymentOptions,
    pub policy: Policy,
}

#[derive(Clone, Debug)]
pub struct RoomStore {
    root: PathBuf,
    quadlet_dir: Option<PathBuf>,
}

impl RoomStore {
    pub fn load(&self, number: u16) -> Result<Room> {
        todo!()
    }
}

pub fn build_template(
    name: &str,
    number: u16,
    token: &str,
    cluster_key: Option<&str>,
    settings: Option<&ClusterSettings>,
) -> Result<ClusterConfig> {
    todo!()
}

pub fn fleet_room(number: u16, token: &str, cluster_key: Option<&str>) -> Result<Room> {
    todo!()
}

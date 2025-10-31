//! Host lifecycle and configuration access through one room Agent and one service.

use crate::{logs::JournalLogs, rooms::RoomStore};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

pub const DEFAULT_LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(900);

pub const AGENT_SOCKET: &str = ".dst-agent.sock";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UnitStatus {
    pub name: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub job_id: u32,
    pub result: String,
}

#[derive(Clone, Debug)]
pub struct Systemd {
    pub executable: PathBuf,
    pub user: bool,
    pub command_timeout: Duration,
}

impl Systemd {
    pub async fn start(&self, unit: &str) -> Result<()> {
        todo!()
    }

    pub async fn stop(&self, unit: &str) -> Result<()> {
        todo!()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PermissionKind {
    Admin,
    Whitelist,
    Ban,
}

pub struct Host {
    pub rooms: RoomStore,
    pub quadlet_dir: PathBuf,
    pub systemd: Systemd,
    pub journals: JournalLogs,
    pub port_pool: std::ops::RangeInclusive<u16>,
}

impl Host {
    pub async fn list(&self) -> Result<Vec<Value>> {
        todo!()
    }

    pub async fn start(&self, number: u16, wait: bool, duration: Duration) -> Result<Value> {
        todo!()
    }

    pub async fn stop(&self, number: u16, wait: bool, duration: Duration) -> Result<Value> {
        todo!()
    }
}

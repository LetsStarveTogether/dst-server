//! Shared host operations for the CLI and Python SDK.

use crate::{
    host::Host,
    model::{Countdown, Request},
    policy::Policy,
    rooms::Room,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Admin,
    Whitelist,
    Ban,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostOperation {
    Status {
        #[serde(default = "yes")]
        game: bool,
    },
    Diagnose,
    Start {
        #[serde(default = "yes")]
        wait: bool,
        #[serde(default = "timeout")]
        timeout: f64,
    },
    Stop {
        #[serde(default = "yes")]
        wait: bool,
        #[serde(default = "timeout")]
        timeout: f64,
    },
    Restart {
        #[serde(default = "yes")]
        wait: bool,
        #[serde(default = "timeout")]
        timeout: f64,
    },
    WaitReady {
        #[serde(default = "timeout")]
        timeout: f64,
    },
    Announce {
        message: String,
        #[serde(default = "one")]
        count: u64,
        #[serde(default = "interval")]
        interval: f64,
    },
    UpdateMods {
        #[serde(default)]
        restart: bool,
        #[serde(default)]
        notice: Option<Countdown>,
    },
    Permission {
        kind: Permission,
        #[serde(default)]
        userid: Option<String>,
        #[serde(default)]
        remove: bool,
    },
    SetPolicy {
        policy: Policy,
    },
    Edit {
        #[serde(default)]
        changes: Vec<(String, Value)>,
        #[serde(default)]
        unset: Vec<String>,
    },
    Call {
        request: Request,
    },
}

impl Host {
    pub async fn operate(&self, number: u16, operation: &HostOperation) -> Result<Value> {
        todo!()
    }

    pub async fn provision(&self, definitions: &[Room]) -> Result<Vec<Value>> {
        todo!()
    }
}

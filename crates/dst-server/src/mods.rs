//! Shared native Mod files and one supervised downloader attempt.
//! The Agent owns room exclusion, the retry budget and any restart afterwards.

use crate::{files::RoomLock, model::Result, rpc::EventHub};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

pub const EXECUTABLE: &str = "bin64/dontstarve_dedicated_server_nullrenderer_x64";

pub const UPDATE_PROCESS_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub const UPDATE_COMPLETE: &str =
    "FinishDownloadingServerMods Complete! Process trying to quit nicely..";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setup {
    pub items: BTreeSet<u64>,
    pub collections: BTreeSet<u64>,
    pub has_code: bool,
}

/// Extract only direct, top-level declarations. Dynamic Lua remains executable
/// by DST itself and is never interpreted by the controller.
pub fn scan_setup(source: &str) -> Result<Setup> {
    todo!()
}

/// The caller must hold the room stopped for preparation and the entire update.
/// This owned value permits releasing a synchronous RoomLock mutex before await.
pub struct PreparedMods {
    executable: PathBuf,
    ugc: PathBuf,
    proxy: Option<String>,
    pub setup: Setup,
}

impl PreparedMods {
    pub fn prepare(room: &mut RoomLock, executable: &Path, proxy: Option<String>) -> Result<Self> {
        todo!()
    }

    pub async fn update(&self, events: &EventHub) -> Result<Value> {
        todo!()
    }
}

//! Consistent, shareable native archives and cancellable multipart uploads.

use crate::configuration;
use crate::files::StoppedRoom;
use crate::settings::ClusterConfig;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::File;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::oneshot;

pub const DEFAULT_COMPRESSION_LEVEL: u32 = 3;

pub const ARTIFACT_LEASE: Duration = Duration::from_secs(30 * 60);

pub const MAX_ARTIFACTS: usize = 8;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExportOptions {
    pub room_id: Option<String>,
    pub encode_user_path: bool,
    pub configuration: Option<ClusterConfig>,
}

/// A complete copy made while the caller held exclusive ownership of a stopped room.
pub struct PreparedArchive {
    staging: TempDir,
    filename: String,
    room_id: String,
    entries: BTreeSet<PathBuf>,
    folded_paths: BTreeSet<String>,
}

pub struct ClusterArchive {
    pub filename: String,
    file: File,
}

impl ClusterArchive {
    pub fn from_file(filename: String, mut file: File) -> Result<Self> {
        todo!()
    }
}

/// A same-host transfer lease. The RPC only carries this receipt; archive bytes
/// remain in a generated, private controller file for at most thirty minutes.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub artifact_id: String,
    pub filename: String,
    pub size: u64,
    pub expires_at_ns: u64,
}

/// Export from an online Agent's stopped room, or verify an inactive service and
/// acquire its native RoomLock before reading an offline room.
pub async fn export_host(
    host: &crate::host::Host,
    number: u16,
    options: ExportOptions,
    level: u32,
) -> Result<ClusterArchive> {
    todo!()
}

/// Dropping this task requests cancellation; its worker still owns multipart cleanup.
pub struct UploadTask {
    cancel: Option<oneshot::Sender<()>>,
    receive: oneshot::Receiver<Result<UploadResult>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct UploadResult {
    pub key: String,
    pub url: Option<String>,
}

/// Deliberately does not implement Debug: these options may contain credentials.
#[derive(Default)]
pub struct S3Options {
    pub bucket: Option<String>,
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    pub session_token: Option<String>,
}

/// Native files are read only during this synchronous call. The caller can resume
/// the room once it returns, even if compression or upload is later cancelled.
pub fn prepare(room: &mut StoppedRoom<'_>, options: &ExportOptions) -> Result<PreparedArchive> {
    todo!()
}

//! Destructive integration checks restricted to explicitly marked disposable rooms.

use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Enumerate native snapshots before loading worlds, or apply exact catalog targets.
/// Target values contain session_id, snapshot_id, world_file and optionally mode="apply".
pub async fn recovery(
    cluster: &Path,
    executable: &Path,
    timeout: u64,
    targets: Option<&BTreeMap<String, Value>>,
) -> Result<Value> {
    todo!()
}

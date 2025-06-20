//! Build and verify the SDK's native DST script bundle without executing Lua.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const ENTRYPOINT: &str = "scripts/globalvariableoverrides.lua";

pub const MANIFEST: &str = "scripts/dst_server_bundle.json";

pub const ORIGINAL_ENTRYPOINT: &[u8] = b"-- Intentionally blank\n";

pub const BOOTSTRAP: &[u8] = b"require(\"dst_server.bootstrap\").start()\n";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptBundle {
    pub path: PathBuf,
    pub sdk_version: String,
    pub source_digest: String,
    pub native_files: usize,
    pub sdk_files: usize,
    pub entrypoint: String,
}

/// Verify all content and the embedded SDK. Supply a trusted native source to
/// verify provenance; an archive's own manifest only detects corruption.
pub fn verify_bundle(path: impl AsRef<Path>, source: Option<&Path>) -> Result<ScriptBundle> {
    todo!()
}

/// Atomically build, rebuild or upgrade a bundle. Run while the game is stopped.
/// Source and output may name the same file.
pub fn build_bundle(source: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<ScriptBundle> {
    todo!()
}

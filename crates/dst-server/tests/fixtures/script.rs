use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use anyhow::Result;

// Concurrent fixture writes can leave an inherited writable FD in another fork,
// making exec of the new script fail with ETXTBSY before that fork reaches exec.
static SCRIPT_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    SCRIPT_TESTS.lock().await
}

pub fn write_executable(path: &Path, body: &str) -> Result<()> {
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

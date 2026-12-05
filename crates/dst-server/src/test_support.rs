//! Shared helpers for crate-internal unit tests.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

pub(crate) const GAME_FIXTURE: &str = include_str!("../tests/fixtures/game.py");

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(0);

/// Atomically write an executable script so concurrent forks never hit `ETXTBSY`.
pub(crate) fn write_executable(path: &Path, body: impl AsRef<[u8]>) {
    let parent = path.parent().expect("executable path has parent");
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".tmp-exec-{}-{seq}", std::process::id()));
    fs::write(&tmp, body).unwrap();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(&tmp, path).unwrap();
}

pub(crate) fn write_marker(path: &Path, contents: &str) {
    let temp = path.with_extension("tmp");
    fs::write(&temp, contents).unwrap();
    fs::rename(&temp, path).unwrap();
}

pub(crate) async fn wait_for(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "condition was not met in time");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

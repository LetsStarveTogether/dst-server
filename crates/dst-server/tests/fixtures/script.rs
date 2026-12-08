use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

/// Write in a child so concurrent forks never inherit a writable script FD (ETXTBSY).
pub(crate) fn write_executable(path: &Path, body: impl AsRef<[u8]>) {
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            r#"tmp="$1.tmp.$$"; cat > "$tmp" && chmod 700 "$tmp" && mv -f "$tmp" "$1""#,
            "--",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn executable fixture writer");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_ref())
        .unwrap();
    assert!(
        child.wait().unwrap().success(),
        "failed to write executable fixture {}",
        path.display()
    );
}

//! Shared helpers for crate-internal unit tests.

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

pub(crate) const GAME_FIXTURE: &str = include_str!("../tests/fixtures/game.py");

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(0);

/// Atomically write an executable script in a short-lived child so concurrent
/// `fork()` calls in other test threads never inherit a writable FD (`ETXTBSY`).
pub(crate) fn write_executable(path: &Path, body: impl AsRef<[u8]>) {
    let parent = path.parent().expect("executable path has parent");
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".tmp-exec-{}-{seq}", std::process::id()));
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            "cat > \"$2\" && chmod 700 \"$2\" && mv -f \"$2\" \"$1\"",
            "--",
        ])
        .arg(path)
        .arg(&tmp)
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

pub(crate) struct HttpRequest {
    pub(crate) headers: String,
    pub(crate) body: Vec<u8>,
}

/// Read one HTTP/1.1 request (headers + Content-Length body) from a test socket.
pub(crate) async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<HttpRequest> {
    use tokio::io::AsyncReadExt;

    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 4096];
    let split = loop {
        let read = stream.read(&mut buffer).await.unwrap();
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..read]);
        assert!(bytes.len() < 256 * 1024);
        if let Some(offset) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            break offset + 4;
        }
    };
    let headers = String::from_utf8(bytes[..split].to_vec()).unwrap();
    let length: usize = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.trim().parse().unwrap())
        .unwrap_or(0);
    while bytes.len() < split + length {
        let read = stream.read(&mut buffer).await.unwrap();
        assert!(read > 0, "unexpected EOF while reading HTTP request body");
        bytes.extend_from_slice(&buffer[..read]);
    }
    Some(HttpRequest {
        headers,
        body: bytes[split..split + length].to_vec(),
    })
}

pub(crate) fn http_response(status: u16, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!(
        "HTTP/1.1 {status} Response\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

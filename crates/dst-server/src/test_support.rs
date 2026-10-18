//! Shared helpers for crate-internal unit tests.

use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

#[path = "../tests/fixtures/script.rs"]
mod script;
pub(crate) use script::write_executable;

pub(crate) const GAME_FIXTURE: &str = include_str!("../tests/fixtures/game.py");

pub(crate) const SAVED_FOREST: &str = r#"return {
    meta={session_identifier="0123456789ABCDEF",saveversion=5.27},ents={},
    map={prefab="forest",width=1,height=1,tiles="VlJTTgABAAAAAQA=",
        topology={ids={},nodes={},edges={},colours={},overrides={},level_type="SURVIVAL"}}
}"#;

/// Pause a child after an async-signal-safe action and return a closure to resume it.
pub(crate) fn paused_before_exec(
    mut action: impl FnMut() -> std::io::Result<()> + Send + Sync + 'static,
) -> impl FnOnce() {
    let (mut parent, child) = UnixStream::pair().unwrap();
    parent
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let parent_fd = parent.as_raw_fd();
    let launched = std::thread::spawn(move || {
        let mut command = Command::new("/bin/true");
        // SAFETY: these test actions and callbacks use only async-signal-safe
        // descriptor calls, with no allocation or inherited mutex access.
        unsafe {
            command.pre_exec(move || {
                libc::close(parent_fd);
                action()?;
                let mut byte = 1_u8;
                if libc::write(child.as_raw_fd(), (&byte as *const u8).cast(), 1) != 1
                    || libc::read(child.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) != 1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.status().unwrap()
    });
    parent.read_exact(&mut [0]).unwrap();
    move || {
        parent.write_all(&[1]).unwrap();
        assert!(launched.join().unwrap().success());
    }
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

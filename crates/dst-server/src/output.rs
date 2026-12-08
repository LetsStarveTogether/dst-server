//! Signal-aware command output. Never set O_NONBLOCK on a descriptor shared with the caller.
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::{FileTypeExt, OpenOptionsExt},
    },
};

use anyhow::Result;
use serde::Serialize;
use tokio::io::{AsyncReadExt, Interest, unix::AsyncFd};

fn write_json(mut out: impl Write, value: &impl Serialize, compact: bool) -> io::Result<()> {
    if compact {
        serde_json::to_writer(&mut out, value)?;
    } else {
        serde_json::to_writer_pretty(&mut out, value)?;
    }
    writeln!(out)?;
    out.flush()
}

pub(crate) fn emit(value: &impl Serialize, compact: bool) -> Result<()> {
    Ok(write_json(
        BufWriter::new(io::stdout().lock()),
        value,
        compact,
    )?)
}

#[derive(Clone, Copy)]
enum Mode {
    Direct,
    Pipe,
    Socket,
}

impl Mode {
    fn open(stream: impl AsFd) -> io::Result<(File, Self)> {
        let file = File::from(stream.as_fd().try_clone_to_owned()?);
        let kind = file.metadata()?.file_type();
        Ok((
            file,
            if kind.is_fifo() {
                Self::Pipe
            } else if kind.is_socket() {
                Self::Socket
            } else {
                Self::Direct
            },
        ))
    }

    fn write(self, mut file: &File, bytes: &[u8]) -> io::Result<usize> {
        let fd = file.as_raw_fd();
        let ptr = bytes.as_ptr().cast();
        // SAFETY: file and the immutable byte slice stay live for this single synchronous write.
        let n = unsafe {
            match self {
                Self::Direct => return file.write(bytes),
                Self::Socket => libc::send(
                    fd,
                    ptr,
                    bytes.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                ),
                Self::Pipe => {
                    let v = libc::iovec {
                        iov_base: ptr.cast_mut(),
                        iov_len: bytes.len(),
                    };
                    libc::pwritev2(fd, &v, 1, -1, libc::RWF_NOWAIT)
                }
            }
        };
        if n >= 0 {
            return Ok(n as usize);
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Unsupported {
            // Older kernels require a separate open file description for nonblocking pipes.
            return File::options()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(format!("/proc/self/fd/{fd}"))?
                .write(bytes);
        }
        Err(error)
    }
}

pub(crate) struct Output {
    stream: Option<Stream>,
    buf: Vec<u8>,
}

impl Output {
    pub(crate) fn stdout() -> io::Result<Self> {
        Ok(Self {
            stream: Stream::open(io::stdout())?,
            buf: vec![0; 8192],
        })
    }

    pub(crate) async fn send(
        &mut self,
        value: impl Serialize + Send + 'static,
        compact: bool,
    ) -> Result<()> {
        let Some(stream) = &self.stream else {
            return emit(&value, compact);
        };
        let mut dst = self.buf.as_mut_slice();
        let write = write_json(&mut dst, &value, compact);
        let remaining = dst.len();
        match write {
            Ok(()) => {
                stream
                    .write_all(&self.buf[..self.buf.len() - remaining])
                    .await?
            }
            Err(e) if e.kind() == io::ErrorKind::WriteZero => {
                // No bytes were sent. Stream large maps, closing the reader on cancellation.
                let (writer, mut reader) = tokio::net::unix::pipe::pipe()?;
                let writer = BufWriter::new(File::from(writer.into_blocking_fd()?));
                let task = tokio::task::spawn_blocking(move || write_json(writer, &value, compact));
                loop {
                    let n = reader.read(&mut self.buf).await?;
                    if n == 0 {
                        break;
                    }
                    stream.write_all(&self.buf[..n]).await?;
                }
                task.await??;
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}

struct Stream {
    fd: AsyncFd<File>,
    mode: Mode,
}

impl Stream {
    fn open(handle: impl AsFd) -> io::Result<Option<Self>> {
        let (file, mode) = Mode::open(handle)?;
        if matches!(mode, Mode::Direct) {
            return Ok(None);
        }
        // SAFETY: AsyncFd exclusively owns the File and keeps its descriptor open and stable.
        let fd = unsafe { AsyncFd::register_with_interest(file, Interest::WRITABLE) }?;
        Ok(Some(Self { fd, mode }))
    }

    async fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let result = self
                .fd
                .async_io(Interest::WRITABLE, |fd| self.mode.write(fd, bytes))
                .await;
            match result {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

pub(crate) async fn send_json(value: impl Serialize + Send + 'static, compact: bool) -> Result<()> {
    Output::stdout()?.send(value, compact).await
}

// Status updates must not delay a probe's deadline or its cleanup.
pub(crate) fn progress(line: std::fmt::Arguments<'_>) {
    if let Ok((file, mode)) = Mode::open(io::stderr()) {
        let _ = mode.write(&file, format!("{line}\n").as_bytes());
    }
}

pub(crate) async fn diagnostic(line: String) {
    use std::time::Duration;
    match Stream::open(io::stderr()) {
        Ok(Some(stream)) => {
            // stderr can point to the same stalled pipe as stdout.
            let _ = tokio::time::timeout(
                Duration::from_millis(250),
                stream.write_all(line.as_bytes()),
            )
            .await;
        }
        Ok(None) => {
            let _ = io::stderr().lock().write_all(line.as_bytes());
        }
        Err(_) => {}
    }
}

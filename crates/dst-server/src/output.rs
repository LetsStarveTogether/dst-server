//! Signal-aware command output. Never set O_NONBLOCK on a descriptor shared with the caller.
use std::{
    fs::File,
    io::{self, BufWriter, IoSlice, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::{FileTypeExt, OpenOptionsExt},
    },
};

use anyhow::Result;
use rustix::{
    io::{Errno, ReadWriteFlags, pwritev2},
    net::{SendFlags, send},
};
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
        match self {
            Self::Direct => file.write(bytes),
            Self::Socket => Ok(send(
                file,
                bytes,
                SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
            )?),
            // Pipes require the current offset (-1) even for a nonblocking write.
            Self::Pipe => match pwritev2(
                file,
                &[IoSlice::new(bytes)],
                u64::MAX,
                ReadWriteFlags::NOWAIT,
            ) {
                // Older kernels require a separate open file description for nonblocking pipes.
                Err(Errno::OPNOTSUPP | Errno::NOSYS) => File::options()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(format!("/proc/self/fd/{}", file.as_raw_fd()))?
                    .write(bytes),
                result => result.map_err(Into::into),
            },
        }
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
                let (reader, writer) = io::pipe()?;
                let mut reader = tokio::net::unix::pipe::Receiver::from_owned_fd(reader.into())?;
                let writer = BufWriter::new(writer);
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

#[tokio::test]
async fn writing_to_pipes_and_sockets_keeps_the_callers_descriptor_blocking() -> io::Result<()> {
    use rustix::fs::{OFlags, fcntl_getfl};
    use std::os::unix::net::UnixStream;

    async fn round_trip(mut reader: impl io::Read, writer: impl AsFd) -> io::Result<()> {
        let stream = Stream::open(&writer)?.expect("pollable output");
        stream.write_all(b"ok").await?;
        assert!(!fcntl_getfl(&writer)?.contains(OFlags::NONBLOCK));
        let mut bytes = [0; 2];
        reader.read_exact(&mut bytes)?;
        assert_eq!(&bytes, b"ok");
        Ok(())
    }

    let (reader, writer) = io::pipe()?;
    round_trip(reader, writer).await?;
    let (reader, writer) = UnixStream::pair()?;
    round_trip(reader, writer).await
}

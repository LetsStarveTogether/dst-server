//! Linux process ownership and the native cloudserver pipes.
//!
//! Each child has its own FD 3 (requests), FD 4 (replies), and FD 5 (lifecycle).
//! Waiting or stopping can be cancelled without cancelling the supervisor.

use std::{
    ffi::OsString,
    io,
    path::PathBuf,
    process::ExitStatus,
    sync::{Arc, atomic::AtomicU64},
};
use tokio::{
    net::unix::pipe,
    sync::{Mutex, OwnedSemaphorePermit, mpsc, watch},
    time::Instant,
};

pub const MAX_REQUEST_BYTES: usize = 4096;

pub const MAX_PROTOCOL_LINE_BYTES: usize = 64 * 1024;

pub const MAX_LOG_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Reply,
    Lifecycle,
    Stdout,
    Stderr,
}

#[derive(Debug)]
pub enum EventKind {
    /// Original bytes, including the newline when present.
    Line(Vec<u8>),
    /// The whole line was discarded; reading resumes at the next newline.
    Oversized,
    ReadError(String),
}

#[derive(Debug)]
pub struct ProcessEvent {
    pub stream: StreamKind,
    pub kind: EventKind,
}

/// Counter arrays are ordered Reply, Lifecycle, Stdout, Stderr.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct OutputStats {
    pub dropped: [u64; 4],
    pub oversized: [u64; 4],
    pub read_errors: [u64; 4],
}

#[derive(Debug, Clone)]
pub struct ExitReport {
    pub status: ExitStatus,
    /// The supervisor requested SIGTERM or SIGKILL for the child.
    pub forced: bool,
    pub output_drained: bool,
    pub protocol_error: Option<String>,
    pub stats: OutputStats,
}

#[derive(Default)]
struct Counters {
    dropped: [AtomicU64; 4],
    oversized: [AtomicU64; 4],
    read_errors: [AtomicU64; 4],
}

struct QueuedEvent {
    event: ProcessEvent,
    _bytes: Option<OwnedSemaphorePermit>,
}

#[derive(Clone, Copy)]
enum Stop {
    Running,
    Terminate(Instant),
    Kill,
}

type Completion = Option<Result<ExitReport, String>>;

/// A single-use process handle. Drop requests a kill; explicit wait confirms reaping.
pub struct GameProcess {
    pid: u32,
    input: Mutex<pipe::Sender>,
    events: Mutex<(mpsc::Receiver<QueuedEvent>, mpsc::Receiver<QueuedEvent>)>,
    stop: watch::Sender<Stop>,
    completion: watch::Receiver<Completion>,
    counters: Arc<Counters>,
}

impl GameProcess {
    pub fn spawn(spec: ProcessSpec) -> io::Result<Self> {
        todo!()
    }

    pub async fn wait(&self) -> io::Result<ExitReport> {
        todo!()
    }
}

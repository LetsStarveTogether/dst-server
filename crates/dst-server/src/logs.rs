//! Bounded local journalctl and Netdata otel-plugin log readers.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    ffi::OsString,
    future::pending,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinHandle,
};

#[derive(Debug)]
pub struct LogProcessError {
    pub command: Vec<OsString>,
    pub returncode: i32,
    pub diagnostics: String,
    pub diagnostics_truncated: bool,
}

#[derive(Debug)]
pub struct JournalCursorError {
    pub cursor: String,
}

#[derive(Default)]
struct Diagnostics {
    bytes: Vec<u8>,
    truncated: bool,
}

struct LogOutput {
    pid: u32,
    lines: mpsc::Receiver<Vec<u8>>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<()>>>,
    diagnostics: Arc<Mutex<Diagnostics>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Forward,
    #[default]
    Backward,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JournalQuery {
    pub limit: usize,
    pub direction: Direction,
    pub cursor: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub namespace: Option<String>,
    pub grep: Option<String>,
}

impl JournalQuery {
    pub fn follow() -> Self {
        todo!()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "JournalFields")]
pub struct JournalRecord {
    pub fields: Map<String, Value>,
}

#[derive(Deserialize)]
struct JournalFields {
    fields: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JournalResult {
    pub records: Vec<JournalRecord>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub diagnostics: String,
    pub diagnostics_truncated: bool,
}

pub struct JournalLogs {
    pub executable: PathBuf,
    pub max_record_bytes: usize,
    pub max_output_bytes: usize,
}

impl JournalLogs {
    pub async fn query(
        &self,
        units: Option<&[String]>,
        request: &JournalQuery,
        completion_timeout: Duration,
    ) -> Result<JournalResult> {
        todo!()
    }

    pub async fn follow(
        &self,
        units: Option<&[String]>,
        request: &JournalQuery,
    ) -> Result<JournalStream> {
        todo!()
    }
}

/// Dropping the stream requests cleanup; `close().await` confirms reaping.
/// Cancelling `next_record` preserves any pending cursor anchor validation.
pub struct JournalStream {
    output: LogOutput,
    cursor: Option<String>,
    grep: bool,
}

/// Read diagnostics while another task is waiting for the next journal record.
#[derive(Clone)]
pub struct JournalDiagnostics(Arc<Mutex<Diagnostics>>);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetdataLogQuery {
    pub since: u32,
    #[serde(default)]
    pub until: Option<u32>,
    #[serde(default)]
    pub service_name: Option<String>,
    #[serde(default)]
    pub service_namespace: Option<String>,
    #[serde(default)]
    pub filters: Vec<(String, String)>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default = "netdata_limit")]
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetdataLogRecord {
    pub timestamp_ns: u64,
    pub fields: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NetdataLogResult {
    pub records: Vec<NetdataLogRecord>,
    pub matched: Option<u64>,
    pub since: u32,
    pub until: u32,
    pub diagnostics: String,
    pub diagnostics_truncated: bool,
}

pub struct NetdataLogs {
    executable: PathBuf,
    stock_config: PathBuf,
    config: PathBuf,
    max_record_bytes: usize,
    max_output_bytes: usize,
    semaphore: Arc<Semaphore>,
}

impl NetdataLogs {
    pub async fn query(
        &self,
        request: &NetdataLogQuery,
        completion_timeout: Duration,
    ) -> Result<NetdataLogResult> {
        todo!()
    }
}

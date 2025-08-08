//! Typed OTLP logs. Empty protobuf values preserve JSON nulls.

use anyhow::Result;
use opentelemetry_proto::tonic::{logs::v1::LogRecord, resource::v1::Resource};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    sync::{Arc, Mutex, atomic::AtomicU64},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};
use tonic::{metadata::MetadataMap, transport::ClientTlsConfig};

/// The event fields already recorded by the Python SDK.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEvent {
    pub event_name: String,
    pub body: Value,
    pub observed_timestamp_ns: u64,
    pub severity_text: String,
    #[serde(default)]
    pub attributes: Map<String, Value>,
}

/// One instance belongs to one source, subscription, or local log sink.
/// Loss at these stages is independent of loss in the OTLP exporter.
#[derive(Debug, Default)]
pub struct StreamLossCounters {
    source_gaps: AtomicU64,
    subscription_dropped: AtomicU64,
    log_dropped: AtomicU64,
}

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct StreamLossSnapshot {
    pub source_gaps: u64,
    pub subscription_dropped: u64,
    pub log_dropped: u64,
}

/// Queue bounds include the active batch, measured in encoded log record bytes.
/// Resource attributes are held once; each record is limited to 64 KiB.
#[derive(Clone)]
pub struct ExportConfig {
    pub endpoint: String,
    pub headers: MetadataMap,
    pub tls: Option<ClientTlsConfig>,
    pub gzip: bool,
    pub queue_capacity: usize,
    pub queue_bytes: usize,
    pub max_batch_records: usize,
    pub max_batch_bytes: usize,
    pub schedule_delay: Duration,
    pub export_timeout: Duration,
    pub drain_timeout: Duration,
}

/// Resolved once per Agent, so every signal can share the same resource identity.
/// Headers and TLS private keys deliberately have no Debug representation here.
pub struct TelemetryConfig {
    pub logs: Option<ExportConfig>,
    pub metrics: Option<ExportConfig>,
    pub traces: Option<ExportConfig>,
    pub resource: Map<String, Value>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct ExportStats {
    pub accepted: u64,
    pub exported: u64,
    pub rejected: u64,
    pub failed: u64,
    pub timed_out: u64,
    pub shutdown_dropped: u64,
    pub invalid: u64,
    pub too_large: u64,
    pub queue_full: u64,
    pub queue_bytes_full: u64,
    pub closed_dropped: u64,
    pub retries: u64,
    pub pending_records: usize,
    pub pending_bytes: usize,
    pub closed: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submission {
    Accepted,
    QueueFull,
    ByteLimit,
    TooLarge,
    Closed,
}

struct PendingLog {
    record: LogRecord,
    bytes: usize,
    sequence: u64,
}

#[derive(Debug, Default, Clone, Copy)]
struct ExportControl {
    flush_through: u64,
    close_deadline: Option<Instant>,
}

#[derive(Debug, Default, Clone, Copy)]
struct ExportProgress {
    completed: u64,
    stopped: bool,
}

/// A nonblocking producer and an independently owned export task.
/// Use `Arc<LogExporter>` to share a producer. Call `close` before stopping Tokio.
pub struct LogExporter {
    sender: Mutex<Option<mpsc::Sender<PendingLog>>>,
    control: watch::Sender<ExportControl>,
    progress: watch::Receiver<ExportProgress>,
    stats: Arc<Mutex<ExportStats>>,
    config: ExportConfig,
    envelope_bytes: usize,
}

impl LogExporter {
    pub fn submit(&self, event: &LogEvent) -> Result<Submission> {
        todo!()
    }

    pub async fn flush(&self) -> Result<ExportStats> {
        todo!()
    }
}

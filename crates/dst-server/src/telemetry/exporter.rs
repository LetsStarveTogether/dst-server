//! Nonblocking OTLP log exporter with bounded queues, retries, and graceful drain.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use opentelemetry_proto::tonic::{
    collector::logs::v1::{ExportLogsServiceRequest, logs_service_client::LogsServiceClient},
    logs::v1::LogRecord,
};
use prost::Message;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, MissedTickBehavior},
};
use tonic::{Code, Request, codec::CompressionEncoding, metadata::MetadataMap, transport::Channel};
use tonic_types::StatusExt;

use super::{ExportConfig, LogEvent, export_request, health, local};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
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

struct ExportState {
    stats: Mutex<ExportStats>,
    health: health::ExporterHealth,
}

/// A nonblocking producer and an independently owned export task.
/// Use `Arc<LogExporter>` to share a producer. Call `close` before stopping Tokio.
pub struct LogExporter {
    sender: Mutex<Option<mpsc::Sender<PendingLog>>>,
    control: watch::Sender<ExportControl>,
    progress: watch::Receiver<ExportProgress>,
    shared: Arc<ExportState>,
    config: ExportConfig,
    envelope_bytes: usize,
}

impl LogExporter {
    /// Starts without contacting the collector; collector availability never
    /// prevents the game from starting. Configuration errors are returned here.
    pub fn new(config: ExportConfig, resource: &Map<String, Value>) -> Result<Self> {
        Self::with_local(config, resource, None)
    }

    pub(crate) fn with_local(
        config: ExportConfig,
        resource: &Map<String, Value>,
        local: Option<local::LocalLog>,
    ) -> Result<Self> {
        config.validate_batch(tokio::sync::Semaphore::MAX_PERMITS)?;
        ensure!(
            config.queue_bytes > 0,
            "OTLP queue byte limit must be positive"
        );
        for (name, duration) in [
            ("schedule delay", config.schedule_delay),
            ("export timeout", config.export_timeout),
            ("drain timeout", config.drain_timeout),
        ] {
            ensure!(
                !duration.is_zero() && Instant::now().checked_add(duration).is_some(),
                "OTLP {name} is outside the supported range"
            );
        }
        let template = export_request(resource, &[])?;
        // Reserve room for growth of the enclosing protobuf length prefixes.
        let envelope_bytes = template.encoded_len() + 16;
        ensure!(envelope_bytes <= 64 * 1024, "OTLP resource exceeds 64 KiB");
        ensure!(
            config.max_batch_bytes > envelope_bytes,
            "OTLP batch byte limit cannot hold its resource"
        );
        let runtime =
            tokio::runtime::Handle::try_current().context("OTLP exporter needs a Tokio runtime")?;
        let mut client = LogsServiceClient::new(config.channel()?)
            .max_encoding_message_size(config.max_batch_bytes)
            .max_decoding_message_size(4 * 1024 * 1024)
            .accept_compressed(CompressionEncoding::Gzip);
        if config.gzip {
            client = client.send_compressed(CompressionEncoding::Gzip);
        }
        let (sender, receiver) = mpsc::channel(config.queue_capacity);
        let (control, control_rx) = watch::channel(ExportControl::default());
        let (progress_tx, progress) = watch::channel(ExportProgress::default());
        let shared = Arc::new(ExportState {
            stats: Mutex::new(ExportStats::default()),
            health: health::ExporterHealth::new(local),
        });
        runtime.spawn(export_worker(
            client,
            template,
            config.clone(),
            receiver,
            control_rx,
            progress_tx,
            shared.clone(),
        ));
        Ok(Self {
            sender: Mutex::new(Some(sender)),
            control,
            progress,
            shared,
            config,
            envelope_bytes,
        })
    }

    /// Never waits for queue space or network I/O. A full queue drops the new
    /// record; accepted records retain their order and delivery budget.
    pub fn submit(&self, event: &LogEvent) -> Result<Submission> {
        let record = event.to_otlp();
        // Publish local health transitions in admission order across producers.
        let sender = self.sender.lock().unwrap();
        let record = match record {
            Ok(record) => record,
            Err(error) => {
                self.shared.stats.lock().unwrap().invalid += 1;
                self.shared
                    .health
                    .observe("logs", "admission", "invalid", None, true, 1);
                return Err(error);
            }
        };
        let result = self.admit(sender.as_ref(), record);
        let reason = match result {
            Submission::Accepted => "accepted",
            Submission::QueueFull => "queue_full",
            Submission::ByteLimit => "byte_full",
            Submission::TooLarge => "too_large",
            Submission::Closed => "closed",
        };
        self.shared.health.observe(
            "logs",
            "admission",
            reason,
            None,
            result != Submission::Accepted,
            1,
        );
        Ok(result)
    }

    fn admit(&self, sender: Option<&mpsc::Sender<PendingLog>>, record: LogRecord) -> Submission {
        let bytes = record.encoded_len();
        let mut stats = self.shared.stats.lock().unwrap();
        let Some(sender) = sender else {
            stats.closed_dropped += 1;
            return Submission::Closed;
        };
        if bytes > 1024 * 1024
            || bytes.saturating_add(self.envelope_bytes + 8) > self.config.max_batch_bytes
        {
            stats.too_large += 1;
            return Submission::TooLarge;
        }
        if stats.pending_records >= self.config.queue_capacity {
            stats.queue_full += 1;
            return Submission::QueueFull;
        }
        if bytes > self.config.queue_bytes.saturating_sub(stats.pending_bytes) {
            stats.queue_bytes_full += 1;
            return Submission::ByteLimit;
        }
        let pending = PendingLog {
            record,
            bytes,
            sequence: stats.accepted + 1,
        };
        match sender.try_send(pending) {
            Ok(()) => {
                stats.accepted += 1;
                stats.pending_records += 1;
                stats.pending_bytes += bytes;
                Submission::Accepted
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                stats.queue_full += 1;
                Submission::QueueFull
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                stats.closed_dropped += 1;
                Submission::Closed
            }
        }
    }

    pub(crate) fn health_counters_for(
        &self,
        transitions: bool,
    ) -> std::collections::BTreeMap<health::HealthKey, u64> {
        self.shared.health.counters_for(transitions)
    }

    pub fn stats(&self) -> ExportStats {
        self.shared.stats.lock().unwrap().clone()
    }

    /// Settles every record accepted before this call. Check the returned loss
    /// counts: completion includes explicit rejection or exhausted retry budget.
    /// Cancellation or a flush timeout only ends the caller's wait.
    pub async fn flush(&self) -> Result<ExportStats> {
        let target = self.stats().accepted;
        self.control
            .send_modify(|control| control.flush_through = control.flush_through.max(target));
        tokio::time::timeout(self.config.drain_timeout, self.wait(target, false))
            .await
            .context("OTLP flush wait timed out; exporter is still running")?
    }

    /// Stops accepting events, then drains within the configured deadline.
    /// Repeated or cancelled calls observe the same independently running close.
    pub async fn close(&self) -> Result<ExportStats> {
        let target = self.begin_close();
        self.wait(target, true).await
    }

    fn begin_close(&self) -> u64 {
        let mut sender = self.sender.lock().unwrap();
        let mut stats = self.shared.stats.lock().unwrap();
        if sender.take().is_some() {
            stats.closed = true;
            self.control.send_modify(|control| {
                control.flush_through = stats.accepted;
                control.close_deadline = Some(Instant::now() + self.config.drain_timeout);
            });
        }
        stats.accepted
    }

    async fn wait(&self, target: u64, stopping: bool) -> Result<ExportStats> {
        let mut progress = self.progress.clone();
        let completed = *progress
            .wait_for(|progress| progress.stopped || (!stopping && progress.completed >= target))
            .await
            .context("OTLP export task stopped unexpectedly")?;
        ensure!(
            completed.completed >= target,
            "OTLP export task left unsettled records"
        );
        Ok(self.stats())
    }
}

impl Drop for LogExporter {
    fn drop(&mut self) {
        self.begin_close();
    }
}

enum BatchResult {
    Delivered {
        rejected: u64,
        warning: Option<String>,
    },
    Failed(String),
    TimedOut,
}

fn batch_len(request: &ExportLogsServiceRequest) -> usize {
    request.resource_logs[0].scope_logs[0].log_records.len()
}

async fn export_worker(
    mut client: LogsServiceClient<Channel>,
    template: ExportLogsServiceRequest,
    config: ExportConfig,
    mut receiver: mpsc::Receiver<PendingLog>,
    mut control: watch::Receiver<ExportControl>,
    progress: watch::Sender<ExportProgress>,
    shared: Arc<ExportState>,
) {
    let mut interval = tokio::time::interval_at(
        Instant::now() + config.schedule_delay,
        config.schedule_delay,
    );
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut batch = Vec::new();
    let envelope_bytes = template.encoded_len() + 16;
    let mut batch_bytes = envelope_bytes;
    let mut next: Option<PendingLog> = None;
    let mut closed = false;
    let mut control_open = true;
    let mut flush = false;
    let mut completed = 0;
    loop {
        let command = *control.borrow_and_update();
        if command
            .close_deadline
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            break;
        }
        if !batch.is_empty()
            && (flush
                || closed
                || batch.len() >= config.max_batch_records
                || (command.flush_through > completed
                    && batch
                        .last()
                        .is_some_and(|item: &PendingLog| item.sequence >= command.flush_through)))
        {
            let count = batch.len() as u64;
            let bytes = batch.iter().map(|item| item.bytes).sum::<usize>();
            completed = batch.last().unwrap().sequence;
            let mut request = template.clone();
            request.resource_logs[0].scope_logs[0].log_records =
                batch.drain(..).map(|item| item.record).collect();
            let result = send_batch(&mut client, &request, &config, &mut control, &shared).await;
            {
                let mut stats = shared.stats.lock().unwrap();
                stats.pending_records -= count as usize;
                stats.pending_bytes -= bytes;
                match result {
                    BatchResult::Delivered { rejected, warning } => {
                        stats.exported += count - rejected;
                        stats.rejected += rejected;
                        stats.last_error = warning;
                    }
                    BatchResult::Failed(error) => {
                        stats.failed += count;
                        stats.last_error = Some(error);
                    }
                    BatchResult::TimedOut => {
                        stats.timed_out += count;
                        stats.last_error = Some("OTLP batch delivery deadline expired".into());
                    }
                }
            }
            progress.send_replace(ExportProgress {
                completed,
                stopped: false,
            });
            batch_bytes = envelope_bytes;
            flush = false;
            continue;
        }
        if closed && batch.is_empty() {
            break;
        }
        if let Some(item) = next.take() {
            batch_bytes += item.bytes + 8;
            batch.push(item);
            continue;
        }
        tokio::select! {
            item = receiver.recv(), if !closed => match item {
                Some(item) => {
                    if batch_bytes + item.bytes + 8 > config.max_batch_bytes {
                        next = Some(item);
                        flush = true;
                    } else {
                        batch_bytes += item.bytes + 8;
                        batch.push(item);
                    }
                }
                None => closed = true,
            },
            _ = interval.tick() => flush = !batch.is_empty(),
            changed = control.changed(), if control_open => {
                control_open = changed.is_ok();
            },
            _ = tokio::time::sleep_until(command.close_deadline.unwrap_or_else(Instant::now)), if command.close_deadline.is_some() => break,
        }
    }
    receiver.close();
    // Every remaining accepted record is in this receiver, batch, or next slot.
    // Drop them together and report the loss even if the close waiter cancelled.
    drop(receiver);
    drop(batch);
    drop(next);
    let (completed, unsettled) = {
        let mut stats = shared.stats.lock().unwrap();
        let unsettled = stats.pending_records as u64;
        stats.shutdown_dropped += unsettled;
        stats.pending_records = 0;
        stats.pending_bytes = 0;
        stats.closed = true;
        (stats.accepted, unsettled)
    };
    shared.health.observe(
        "logs",
        "shutdown",
        if unsettled > 0 {
            "unsettled"
        } else {
            "completed"
        },
        None,
        unsettled > 0,
        unsettled,
    );
    progress.send_replace(ExportProgress {
        completed,
        stopped: true,
    });
}

async fn send_batch(
    client: &mut LogsServiceClient<Channel>,
    request: &ExportLogsServiceRequest,
    config: &ExportConfig,
    control: &mut watch::Receiver<ExportControl>,
    shared: &ExportState,
) -> BatchResult {
    let deadline = Instant::now() + config.export_timeout;
    let export = retry_batch(client, request, &config.headers, shared);
    tokio::pin!(export);
    let mut control_open = true;
    loop {
        let deadline = control
            .borrow_and_update()
            .close_deadline
            .map_or(deadline, |close| close.min(deadline));
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => {
                shared.health.observe("logs", "export", "confirmation_timeout", None, true, batch_len(request) as u64);
                return BatchResult::TimedOut;
            },
            result = &mut export => return result,
            changed = control.changed(), if control_open => control_open = changed.is_ok(),
        }
    }
}

async fn retry_batch(
    client: &mut LogsServiceClient<Channel>,
    batch: &ExportLogsServiceRequest,
    headers: &MetadataMap,
    shared: &ExportState,
) -> BatchResult {
    let mut backoff = Duration::from_millis(100);
    let mut retrying = false;
    loop {
        if retrying {
            shared.stats.lock().unwrap().retries += 1;
        }
        let mut request = Request::new(batch.clone());
        *request.metadata_mut() = headers.clone();
        match client.export(request).await {
            Ok(response) => {
                let partial = response.into_inner().partial_success.unwrap_or_default();
                let count = batch_len(batch) as i64;
                if !(0..=count).contains(&partial.rejected_log_records) {
                    shared.health.observe(
                        "logs",
                        "export",
                        "invalid_response",
                        Some(0),
                        true,
                        count as u64,
                    );
                    return BatchResult::Failed(
                        "collector returned an invalid rejected record count".into(),
                    );
                }
                shared.health.observe(
                    "logs",
                    "export",
                    if partial.rejected_log_records > 0 {
                        "partial_rejection"
                    } else if !partial.error_message.is_empty() {
                        "partial_warning"
                    } else {
                        "acknowledged"
                    },
                    Some(0),
                    partial.rejected_log_records > 0 || !partial.error_message.is_empty(),
                    partial.rejected_log_records as u64,
                );
                return BatchResult::Delivered {
                    rejected: partial.rejected_log_records as u64,
                    warning: (!partial.error_message.is_empty())
                        .then(|| partial.error_message.chars().take(1024).collect()),
                };
            }
            Err(status) => {
                let retry_info = status.get_details_retry_info();
                let temporary = matches!(
                    status.code(),
                    Code::Cancelled
                        | Code::DeadlineExceeded
                        | Code::Aborted
                        | Code::OutOfRange
                        | Code::Unavailable
                        | Code::DataLoss
                ) || (status.code() == Code::ResourceExhausted
                    && retry_info.is_some());
                let error: String = format!("{}: {}", status.code(), status.message())
                    .chars()
                    .take(1024)
                    .collect();
                shared.health.observe(
                    "logs",
                    "export",
                    if temporary {
                        "retry"
                    } else {
                        "permanent_error"
                    },
                    Some(status.code() as i32),
                    true,
                    batch_len(batch) as u64,
                );
                if !temporary {
                    return BatchResult::Failed(error);
                }
                shared.stats.lock().unwrap().last_error = Some(error);
                let retry_after = retry_info
                    .and_then(|info| info.retry_delay)
                    .unwrap_or_default();
                // Spread retries even when a collector gives several rooms the same minimum wait.
                let jittered_backoff = backoff.mul_f64(0.5 + fastrand::f64() * 0.5);
                tokio::time::sleep(retry_after.saturating_add(jittered_backoff)).await;
                backoff = backoff.saturating_mul(2).min(Duration::from_secs(5));
                retrying = true;
            }
        }
    }
}

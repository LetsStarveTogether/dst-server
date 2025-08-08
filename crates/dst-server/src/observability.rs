//! Metrics and operation spans use the official OpenTelemetry SDK and exporters.

use anyhow::Result;
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, UpDownCounter},
    trace::Span,
};
use opentelemetry_sdk::{
    metrics::SdkMeterProvider,
    trace::{SdkTracer, SdkTracerProvider},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::Instant,
};
use tokio::sync::watch;

type Shutdown = Option<std::result::Result<(), String>>;

pub struct Observability {
    metrics: Option<SdkMeterProvider>,
    traces: Option<SdkTracerProvider>,
    tracer: Option<SdkTracer>,
    operation_duration: Histogram<f64>,
    process_count: UpDownCounter<i64>,
    player_count: UpDownCounter<i64>,
    client_count: UpDownCounter<i64>,
    telemetry_event_count: Counter<u64>,
    player_action_count: Counter<u64>,
    shards: Mutex<BTreeMap<(String, String), ShardMetrics>>,
    shutdown: Mutex<Option<watch::Receiver<Shutdown>>>,
}

#[derive(Default)]
struct ShardMetrics {
    nonce: String,
    generation: Option<u64>,
    process_up: bool,
    players: BTreeMap<u64, String>,
    clients: BTreeSet<String>,
    player_count: i64,
    client_count: i64,
    gaps: u64,
    invalid: u64,
    stale: u64,
}

impl Observability {
    pub fn begin_operation(
        &self,
        cluster: &str,
        shard: Option<&str>,
        method: &str,
        session: Option<&str>,
    ) -> OperationObservation {
        todo!()
    }
}

pub struct OperationObservation {
    span: Option<opentelemetry_sdk::trace::Span>,
    duration: Histogram<f64>,
    attributes: Vec<KeyValue>,
    started: Instant,
    finished: bool,
}

//! Typed OTLP logs. Empty protobuf values preserve JSON nulls.

mod config;
mod exporter;
pub(crate) mod health;
mod identity;
pub(crate) mod local;
pub(crate) mod management;

use anyhow::{Context, Result, bail, ensure};
use opentelemetry_proto::tonic::{
    collector::logs::v1::ExportLogsServiceRequest,
    common::v1::{AnyValue, ArrayValue, InstrumentationScope, KeyValue, KeyValueList, any_value},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber},
    resource::v1::Resource,
};
use prost::Message;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub use config::{ExportConfig, TelemetryConfig};
pub(crate) use config::{ExportSetup, MAX_SPAN_QUEUE_SIZE, room_export};
pub use exporter::{ExportStats, LogExporter, Submission};
pub use local::LocalOutputStats;

// Each JSON object adds three protobuf message levels. Leave room for the
// enclosing log/resource messages within prost's default recursion limit.
const MAX_VALUE_DEPTH: usize = 24;

/// The event fields already recorded by the Python SDK.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEvent {
    pub event_name: String,
    pub body: Value,
    pub observed_timestamp_ns: u64,
    pub severity_text: String,
    #[serde(default)]
    pub attributes: Map<String, Value>,
    #[serde(flatten, default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<LogTrace>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogTrace {
    pub trace_id: String,
    pub span_id: String,
    pub trace_flags: u8,
}

impl LogTrace {
    pub(crate) fn ids(
        &self,
    ) -> Result<(opentelemetry::trace::TraceId, opentelemetry::trace::SpanId)> {
        use opentelemetry::trace::{SpanId, TraceId};

        let trace_id = TraceId::from_hex(&self.trace_id)?;
        let span_id = SpanId::from_hex(&self.span_id)?;
        ensure!(
            self.trace_id.len() == 32
                && self.span_id.len() == 16
                && self.trace_id.bytes().all(|b| b.is_ascii_hexdigit())
                && self.span_id.bytes().all(|b| b.is_ascii_hexdigit())
                && trace_id != TraceId::INVALID
                && span_id != SpanId::INVALID,
            "invalid log trace identity"
        );
        Ok((trace_id, span_id))
    }
}

pub(crate) fn log_severity(text: &str) -> Result<(String, SeverityNumber)> {
    let text = text.to_ascii_uppercase();
    let level = SeverityNumber::from_str_name(&format!("SEVERITY_NUMBER_{text}"))
        .context("unknown OpenTelemetry severity")?;
    Ok((text, level))
}

#[derive(Serialize)]
struct LocalRecord<'a> {
    #[serde(flatten)]
    log: &'a LogEvent,
    resource: &'a Map<String, Value>,
}

impl LogEvent {
    pub(crate) fn new(event_name: &str, body: Value, severity: &str) -> Self {
        Self {
            event_name: event_name.into(),
            body,
            severity_text: severity.into(),
            observed_timestamp_ns: crate::operation::timestamp(),
            attributes: Map::from_iter([(
                "log.record.uid".into(),
                json!(ulid::Ulid::generate().to_string()),
            )]),
            trace: None,
        }
    }

    pub(crate) fn correlate(&mut self, context: &crate::operation::OperationContext) {
        self.attributes
            .insert("dst.operation.id".into(), json!(context.id));
        if let Some(parent) = &context.parent_id {
            self.attributes
                .insert("dst.operation.parent_id".into(), json!(parent));
        }
        self.attributes
            .insert("dst.operation.source".into(), json!(context.source));
        self.attributes
            .insert("dst.operation.layer".into(), json!(context.layer.as_str()));
        self.trace = context
            .span
            .as_ref()
            .filter(|span| span.is_valid())
            .map(|span| LogTrace {
                trace_id: span.trace_id().to_string(),
                span_id: span.span_id().to_string(),
                trace_flags: span.trace_flags().to_u8(),
            });
    }

    /// Convert once before delivering the observation to local and remote sinks.
    pub fn from_driver(event: crate::driver::DriverEvent, cluster: &str) -> Result<Self> {
        use crate::driver::DriverEventKind;
        let mut attributes = Map::from_iter([
            ("log.record.uid".into(), event.id.into()),
            ("dst.cluster.name".into(), cluster.into()),
            ("dst.shard.name".into(), event.shard.into()),
        ]);
        if let Some(generation) = event.generation {
            attributes.insert("dst.runtime.generation".into(), generation.into());
        }
        let operational = |prefix: &str, data: Value| -> Result<_> {
            let name = data["event"]
                .as_str()
                .context("missing operational event name")?;
            let severity = if name == "process_exited" {
                let exit = &data["exit"];
                if exit["returncode"] != 0
                    || exit["output_drained"] != true
                    || !exit["protocol_error"].is_null()
                    || !data["control_error"].is_null()
                {
                    "ERROR"
                } else if exit["forced"] == true {
                    "WARN"
                } else {
                    "INFO"
                }
            } else {
                "INFO"
            };
            Ok((format!("{prefix}.{name}"), data, severity))
        };
        let (event_name, body, severity) = match event.kind {
            DriverEventKind::Telemetry(game) => {
                ensure!(
                    game.nonce == event.nonce && Some(game.generation.0) == event.generation,
                    "telemetry observation identity does not match its source"
                );
                attributes.insert("dst.event.sequence".into(), game.seq.0.into());
                attributes.insert("dst.tick".into(), game.tick.0.into());
                attributes.insert("dst.monotonic_ms".into(), game.monotonic_ms.0.into());
                if let Some(session) = game.session_id {
                    attributes.insert("dst.session.id".into(), session.0.into());
                }
                if let Some(cycle) = game.cycle {
                    attributes.insert("dst.world.cycle".into(), cycle.0.into());
                }
                (game.body.name().into(), game.body.into_data(), "INFO")
            }
            DriverEventKind::Lifecycle(data) => operational("dst.server", data)?,
            DriverEventKind::Control(data) => operational("dst.control", data)?,
            DriverEventKind::Diagnostic(data) => ("dst.runtime.diagnostic".into(), data, "ERROR"),
            DriverEventKind::Log(data) => {
                let severity = if data["stream"] == "stderr" {
                    "WARN"
                } else {
                    "INFO"
                };
                ("dst.server.log".into(), data, severity)
            }
        };
        attributes.insert("dst.game.attempt.id".into(), event.nonce.into());
        Ok(Self {
            event_name,
            body,
            observed_timestamp_ns: event.observed_timestamp_ns,
            severity_text: severity.into(),
            attributes,
            trace: None,
        })
    }

    pub fn to_otlp(&self) -> Result<LogRecord> {
        ensure!(!self.event_name.is_empty(), "event_name cannot be empty");
        let (severity_text, severity) = log_severity(&self.severity_text)?;
        let (trace_id, span_id, flags) = if let Some(trace) = &self.trace {
            let (trace_id, span_id) = trace.ids()?;
            (
                trace_id.to_bytes().to_vec(),
                span_id.to_bytes().to_vec(),
                u32::from(trace.trace_flags),
            )
        } else {
            (Vec::new(), Vec::new(), 0)
        };
        Ok(LogRecord {
            event_name: self.event_name.clone(),
            body: Some(any_value(&self.body).context("invalid log body")?),
            // Lua gameplay occurrence times are relative to the game process.
            time_unix_nano: if self.attributes.contains_key("dst.event.sequence") {
                0
            } else {
                self.observed_timestamp_ns
            },
            observed_time_unix_nano: self.observed_timestamp_ns,
            severity_number: severity as i32,
            severity_text,
            attributes: attributes(&self.attributes, 0).context("invalid log attributes")?,
            trace_id,
            span_id,
            flags,
            ..Default::default()
        })
    }
}

/// Reserve the complete static envelope before accepting a room configuration.
pub(crate) fn validate_context<'a>(
    resource: &Map<String, Value>,
    cluster: &str,
    shards: impl IntoIterator<Item = &'a str>,
) -> crate::model::Result<()> {
    let invalid = || {
        crate::model::Error::new(
            crate::model::ErrorCode::Overflow,
            "telemetry resource or room context exceeds its size limit",
        )
    };
    let template = export_request(resource, &[]).map_err(|_| invalid())?;
    if template.encoded_len().saturating_add(16) > 64 * 1024 {
        return Err(invalid());
    }
    for shard in shards {
        let log = LogEvent {
            trace: None,
            event_name: "x".repeat(128),
            body: Value::Null,
            observed_timestamp_ns: u64::MAX,
            severity_text: "ERROR".into(),
            attributes: json!({
                "dst.cluster.name": cluster,
                "dst.shard.name": shard,
                "log.record.uid": "7ZZZZZZZZZZZZZZZZZZZZZZZZZ",
                "dst.game.attempt.id": "7ZZZZZZZZZZZZZZZZZZZZZZZZZ",
                "dst.room.attempt.id": "7ZZZZZZZZZZZZZZZZZZZZZZZZZ",
                "dst.operation.id": "7ZZZZZZZZZZZZZZZZZZZZZZZZZ",
                "dst.operation.parent_id": "7ZZZZZZZZZZZZZZZZZZZZZZZZZ",
                "dst.operation.source": "agent_shutdown",
                "dst.operation.layer": "request",
                "dst.runtime.generation": u64::MAX,
                "dst.event.sequence": u64::MAX,
                "dst.tick": u64::MAX,
                "dst.monotonic_ms": u64::MAX,
                "dst.session.id": "🌲".repeat(128),
                "dst.world.cycle": u64::MAX,
            })
            .as_object()
            .unwrap()
            .clone(),
        };
        let mut value = serde_json::to_value(LocalRecord {
            log: &log,
            resource,
        })
        .map_err(|_| invalid())?;
        // Native trace fields are optional; reserve their longest serialized form too.
        value["trace_id"] = json!("f".repeat(32));
        value["span_id"] = json!("f".repeat(16));
        value["trace_flags"] = json!(255);
        crate::rpc::validate_static_context(&value).map_err(|_| invalid())?;
    }
    Ok(())
}

/// Build one batch for a single resource without changing event or value types.
pub fn export_request(
    resource_attributes: &Map<String, Value>,
    events: &[LogEvent],
) -> Result<ExportLogsServiceRequest> {
    Ok(ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: attributes(resource_attributes, 0)
                    .context("invalid resource attributes")?,
                ..Default::default()
            }),
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: "dst-server".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    ..Default::default()
                }),
                log_records: events
                    .iter()
                    .map(LogEvent::to_otlp)
                    .collect::<Result<_>>()?,
                ..Default::default()
            }],
            ..Default::default()
        }],
    })
}

/// Convert JSON directly to protobuf. Integers never pass through a float.
pub fn any_value(value: &Value) -> Result<AnyValue> {
    convert_value(value, 0)
}

fn convert_value(value: &Value, depth: usize) -> Result<AnyValue> {
    ensure!(
        depth <= MAX_VALUE_DEPTH,
        "log value nesting exceeds {MAX_VALUE_DEPTH}"
    );
    use any_value::Value as Proto;
    let value = match value {
        Value::Null => None,
        Value::Bool(value) => Some(Proto::BoolValue(*value)),
        Value::String(value) => Some(Proto::StringValue(value.clone())),
        Value::Number(value) => Some(if let Some(value) = value.as_i64() {
            Proto::IntValue(value)
        } else if value.is_f64() {
            let value = value.as_f64().context("log number must be finite")?;
            ensure!(value.is_finite(), "log number must be finite");
            Proto::DoubleValue(value)
        } else {
            bail!("log number must be a signed 64-bit integer or a finite float");
        }),
        Value::Array(values) => Some(Proto::ArrayValue(ArrayValue {
            values: values
                .iter()
                .map(|value| convert_value(value, depth + 1))
                .collect::<Result<_>>()?,
        })),
        Value::Object(values) => Some(Proto::KvlistValue(KeyValueList {
            values: attributes(values, depth + 1)?,
        })),
    };
    Ok(AnyValue { value })
}

fn attributes(values: &Map<String, Value>, depth: usize) -> Result<Vec<KeyValue>> {
    values
        .iter()
        .map(|(key, value)| {
            Ok(KeyValue {
                key: key.clone(),
                value: Some(convert_value(value, depth).with_context(|| format!("key {key:?}"))?),
                ..Default::default()
            })
        })
        .collect()
}

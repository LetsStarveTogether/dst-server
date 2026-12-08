//! OTLP exporter configuration from standard OpenTelemetry environment variables.

use std::{io::Read, os::unix::fs::OpenOptionsExt, path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use tonic::{
    metadata::{MetadataKey, MetadataMap, MetadataValue},
    transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity},
};

use super::identity;

pub(crate) const MAX_SPAN_QUEUE_SIZE: usize = 65_536;

/// Queue bounds include the active batch, measured in encoded log record bytes.
/// Resource attributes are held once; each record is limited to 1 MiB.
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

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://localhost:4317".into(),
            headers: MetadataMap::new(),
            tls: None,
            gzip: false,
            queue_capacity: 2048,
            queue_bytes: 16 * 1024 * 1024,
            max_batch_records: 512,
            max_batch_bytes: 3 * 1024 * 1024,
            schedule_delay: Duration::from_secs(1),
            export_timeout: Duration::from_secs(10),
            drain_timeout: Duration::from_secs(30),
        }
    }
}

impl ExportConfig {
    pub(crate) fn validate_batch(&self, max_capacity: usize) -> Result<()> {
        ensure!(
            (1..=max_capacity).contains(&self.queue_capacity),
            "OTLP queue capacity is outside the supported range"
        );
        ensure!(
            (1..=self.queue_capacity).contains(&self.max_batch_records),
            "OTLP batch size must be positive and bounded by its queue"
        );
        Ok(())
    }

    pub(crate) fn channel(&self) -> Result<Channel> {
        let mut endpoint = Endpoint::from_shared(self.endpoint.clone())?
            .connect_timeout(self.export_timeout)
            .timeout(self.export_timeout)
            .buffer_size(1)
            .concurrency_limit(1);
        match endpoint.uri().scheme_str() {
            Some("https") => {
                endpoint = endpoint.tls_config(
                    self.tls
                        .clone()
                        .unwrap_or_else(|| ClientTlsConfig::new().with_native_roots()),
                )?;
            }
            Some("http") => ensure!(
                self.tls.is_none(),
                "TLS configuration requires an https endpoint"
            ),
            _ => bail!("OTLP endpoint must use http or https"),
        }
        Ok(endpoint.connect_lazy())
    }
}

/// Export settings and static resource attributes for one telemetry configuration.
/// Headers and TLS private keys deliberately have no Debug representation here.
#[derive(Default)]
pub struct TelemetryConfig {
    pub logs: Option<ExportConfig>,
    pub metrics: Option<ExportConfig>,
    pub traces: Option<ExportConfig>,
    pub resource: Map<String, Value>,
}

#[derive(Clone, Copy)]
pub(crate) enum ExportSetup {
    Strict,
    Room,
}

impl ExportSetup {
    pub(crate) fn check<T>(self, name: &str, result: Result<Option<T>>) -> Result<Option<T>> {
        match self {
            Self::Strict => result,
            Self::Room => Ok(room_export(name, result)),
        }
    }
}

pub(crate) fn room_export<T>(name: &str, result: Result<Option<T>>) -> Option<T> {
    result.unwrap_or_else(|error| {
        crate::output::progress(format_args!("dst-server: OTLP {name} disabled: {error}"));
        None
    })
}

struct BatchEnvSpec {
    max_queue_env: &'static str,
    max_batch_env: &'static str,
    max_capacity: usize,
}

struct SignalSpec {
    name: &'static str,
    default_schedule_delay_secs: u64,
    timeout_env: &'static str,
    interval_env: &'static str,
    batch: Option<BatchEnvSpec>,
}

const LOGS_SPEC: SignalSpec = SignalSpec {
    name: "LOGS",
    default_schedule_delay_secs: 1,
    timeout_env: "OTEL_BLRP_EXPORT_TIMEOUT",
    interval_env: "OTEL_BLRP_SCHEDULE_DELAY",
    batch: Some(BatchEnvSpec {
        max_queue_env: "OTEL_BLRP_MAX_QUEUE_SIZE",
        max_batch_env: "OTEL_BLRP_MAX_EXPORT_BATCH_SIZE",
        max_capacity: tokio::sync::Semaphore::MAX_PERMITS,
    }),
};

const METRICS_SPEC: SignalSpec = SignalSpec {
    name: "METRICS",
    default_schedule_delay_secs: 60,
    timeout_env: "OTEL_METRIC_EXPORT_TIMEOUT",
    interval_env: "OTEL_METRIC_EXPORT_INTERVAL",
    batch: None,
};

const TRACES_SPEC: SignalSpec = SignalSpec {
    name: "TRACES",
    default_schedule_delay_secs: 5,
    timeout_env: "OTEL_BSP_EXPORT_TIMEOUT",
    interval_env: "OTEL_BSP_SCHEDULE_DELAY",
    batch: Some(BatchEnvSpec {
        max_queue_env: "OTEL_BSP_MAX_QUEUE_SIZE",
        max_batch_env: "OTEL_BSP_MAX_EXPORT_BATCH_SIZE",
        max_capacity: MAX_SPAN_QUEUE_SIZE,
    }),
};

impl TelemetryConfig {
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// An explicit lookup keeps configuration tests independent of process env.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self> {
        Self::read(lookup, ExportSetup::Strict)
    }

    pub(crate) fn for_agent(lookup: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let mut config = Self::read(&lookup, ExportSetup::Room)?;
        if config.configured_room_name().is_none()
            && let Some(unit) = lookup(crate::deployment::SYSTEMD_UNIT_ENV)
            && let Some(name) = unit
                .strip_suffix(".service")
                .filter(|name| !name.is_empty())
        {
            config
                .resource
                .insert("dst.cluster.name".into(), json!(name));
        }
        Ok(config)
    }

    fn read(lookup: impl Fn(&str) -> Option<String>, setup: ExportSetup) -> Result<Self> {
        let get = |name: &str| lookup(name).filter(|value| !value.is_empty());
        let mut resource = Map::new();
        let attributes = get("OTEL_RESOURCE_ATTRIBUTES")
            .map(|v| environment_pairs(&v))
            .transpose();
        if let Some(pairs) = setup.check("resource attributes", attributes)? {
            for (key, value) in pairs {
                resource.insert(key, Value::String(value));
            }
        }
        if let Some(value) = get("OTEL_SERVICE_NAME") {
            resource.insert("service.name".into(), Value::String(value));
        }
        resource.remove("service.instance.id");
        identity::apply(&mut resource, None);
        let signal = |spec: &SignalSpec| setup.check(spec.name, exporter_settings(&get, spec));
        Ok(Self {
            logs: signal(&LOGS_SPEC)?,
            metrics: signal(&METRICS_SPEC)?,
            traces: signal(&TRACES_SPEC)?,
            resource,
        })
    }

    fn configured_room_name(&self) -> Option<&str> {
        self.resource
            .get("dst.cluster.name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
    }

    pub(crate) fn bind_room(&mut self, executable: &Path, directory: &Path) -> String {
        let room = self
            .configured_room_name()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                directory
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        identity::apply(&mut self.resource, Some(executable));
        self.resource.insert(
            "service.instance.id".into(),
            json!(ulid::Ulid::generate().to_string()),
        );
        self.resource.insert("dst.cluster.name".into(), json!(room));
        room
    }
}

fn exporter_settings(
    get: &impl Fn(&str) -> Option<String>,
    spec: &SignalSpec,
) -> Result<Option<ExportConfig>> {
    let signal = spec.name;
    let setting = |suffix: &str| {
        get(&format!("OTEL_EXPORTER_OTLP_{signal}_{suffix}"))
            .or_else(|| get(&format!("OTEL_EXPORTER_OTLP_{suffix}")))
    };
    let enabled = !get("OTEL_SDK_DISABLED").is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let exporter = get(&format!("OTEL_{signal}_EXPORTER")).unwrap_or_else(|| "otlp".into());
    if !enabled || exporter.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    ensure!(
        exporter.eq_ignore_ascii_case("otlp"),
        "OTEL_{signal}_EXPORTER must be otlp or none"
    );
    ensure!(
        setting("PROTOCOL").is_none_or(|value| value.eq_ignore_ascii_case("grpc")),
        "the {signal} exporter supports the grpc OTLP protocol"
    );
    let mut config = ExportConfig {
        schedule_delay: Duration::from_secs(spec.default_schedule_delay_secs),
        ..ExportConfig::default()
    };
    if let Some(endpoint) = setting("ENDPOINT") {
        let endpoint = if endpoint.contains("://") {
            endpoint
        } else {
            let insecure =
                setting("INSECURE").is_some_and(|value| value.eq_ignore_ascii_case("true"));
            format!("{}://{endpoint}", if insecure { "http" } else { "https" })
        };
        let url = reqwest::Url::parse(&endpoint)
            .map_err(|_| anyhow::anyhow!("invalid OTLP endpoint URL"))?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "OTLP endpoint must be an HTTP URL without embedded credentials, query or fragment"
        );
        config.endpoint = endpoint;
    }
    if let Some(value) = setting("HEADERS") {
        for (key, value) in environment_pairs(&value)? {
            let key: MetadataKey<_> = key
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid OTLP metadata key"))?;
            let mut value: MetadataValue<_> = value
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid OTLP metadata value"))?;
            value.set_sensitive(true);
            config.headers.insert(key, value);
        }
    }
    if let Some(value) = setting("COMPRESSION") {
        ensure!(
            value.eq_ignore_ascii_case("none") || value.eq_ignore_ascii_case("gzip"),
            "OTLP compression must be gzip or none"
        );
        config.gzip = value.eq_ignore_ascii_case("gzip");
    }
    let milliseconds = |value: Option<String>, name: &str, default: Duration| -> Result<Duration> {
        value.map_or(Ok(default), |value| {
            let value: u64 = value
                .parse()
                .map_err(|_| anyhow::anyhow!("{name} must be milliseconds"))?;
            ensure!(value > 0, "{name} must be positive");
            Ok(Duration::from_millis(value))
        })
    };
    config.export_timeout =
        milliseconds(setting("TIMEOUT"), "OTLP timeout", config.export_timeout)?;
    if let Some(value) = get(spec.timeout_env) {
        config.export_timeout = config.export_timeout.min(milliseconds(
            Some(value),
            spec.timeout_env,
            config.export_timeout,
        )?);
    }
    config.schedule_delay = milliseconds(
        get(spec.interval_env),
        spec.interval_env,
        config.schedule_delay,
    )?;
    if let Some(batch) = &spec.batch {
        for (name, target) in [
            (batch.max_queue_env, &mut config.queue_capacity),
            (batch.max_batch_env, &mut config.max_batch_records),
        ] {
            if let Some(value) = get(name) {
                *target = value
                    .parse()
                    .map_err(|_| anyhow::anyhow!("{name} must be a positive integer"))?;
                ensure!(*target > 0, "{name} must be positive");
            }
        }
        config.validate_batch(batch.max_capacity)?;
    }
    let certificate = setting("CERTIFICATE");
    let client_certificate = setting("CLIENT_CERTIFICATE");
    let client_key = setting("CLIENT_KEY");
    ensure!(
        client_certificate.is_some() == client_key.is_some(),
        "OTLP client certificate and key must be configured together"
    );
    if config.endpoint.starts_with("https://") {
        let mut tls = ClientTlsConfig::new().with_native_roots();
        if let Some(path) = certificate {
            tls = tls.ca_certificate(Certificate::from_pem(read_tls_file(&path)?));
        }
        if let (Some(certificate), Some(key)) = (client_certificate, client_key) {
            tls = tls.identity(Identity::from_pem(
                read_tls_file(&certificate)?,
                read_tls_file(&key)?,
            ));
        }
        config.tls = Some(tls);
    } else {
        ensure!(
            certificate.is_none() && client_certificate.is_none(),
            "OTLP certificate configuration requires an https endpoint"
        );
    }
    Ok(Some(config))
}

fn read_tls_file(path: &str) -> Result<Vec<u8>> {
    let unreadable = || anyhow::anyhow!("could not read an OTLP TLS credential file");
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| unreadable())?;
    ensure!(
        file.metadata().is_ok_and(|meta| meta.is_file()),
        "OTLP TLS credentials must be regular files"
    );
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|_| unreadable())?;
    Ok(bytes)
}

fn environment_pairs(value: &str) -> Result<Vec<(String, String)>> {
    value
        .split(',')
        .map(|pair| {
            let (key, value) = pair
                .trim()
                .split_once('=')
                .context("OTLP environment fields must be key=value pairs")?;
            ensure!(
                !key.trim().is_empty(),
                "OTLP environment field names must be nonempty"
            );
            let value = percent_encoding::percent_decode_str(value.trim())
                .decode_utf8()
                .map_err(|_| anyhow::anyhow!("OTLP environment values must be UTF-8"))?;
            Ok((key.trim().to_owned(), value.into_owned()))
        })
        .collect()
}

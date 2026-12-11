use anyhow::{Result, ensure};

use super::REDACTED;
use crate::{
    configuration::validate_shard_name,
    host_stats_capnp as wire,
    room_capnp::value,
    rpc::{
        MAX_OUTCOME, StreamKind,
        codec::{read_dynamic, write_dynamic},
    },
    status::TelemetryStats,
};

pub(crate) fn write_counters(
    mut out: wire::counters::Builder<'_>,
    [reply, lifecycle, stdout, stderr]: [u64; 4],
) {
    out.set_reply(reply);
    out.set_lifecycle(lifecycle);
    out.set_stdout(stdout);
    out.set_stderr(stderr);
}

pub(crate) fn read_counters(reader: wire::counters::Reader<'_>) -> [u64; 4] {
    [
        reader.get_reply(),
        reader.get_lifecycle(),
        reader.get_stdout(),
        reader.get_stderr(),
    ]
}

fn validate_names(stats: &TelemetryStats) -> Result<()> {
    for name in stats.rpc.keys() {
        name.parse::<StreamKind>()?;
    }
    for shard in stats.processes.keys().chain(stats.receivers.keys()) {
        validate_shard_name(shard)?;
    }
    Ok(())
}

pub(super) fn write_stats(out: value::Builder<'_>, stats: &TelemetryStats) -> Result<()> {
    validate_names(stats)?;
    let mut public = stats.clone();
    public.statistics_error = public.statistics_error.map(|_| REDACTED.into());
    if let Some(exporter) = &mut public.exporter
        && exporter.last_error.is_some()
    {
        exporter.last_error = Some(REDACTED.into());
    }
    write_dynamic(out, &serde_json::to_value(public)?, MAX_OUTCOME)?;
    Ok(())
}

pub(super) fn read_stats(reader: value::Reader<'_>) -> Result<TelemetryStats> {
    let stats: TelemetryStats = serde_json::from_value(read_dynamic(reader, MAX_OUTCOME)?)?;
    validate_names(&stats)?;
    ensure!(
        matches!(stats.statistics_error.as_deref(), None | Some(REDACTED)),
        "unexpected statistics diagnostics"
    );
    if let Some(exporter) = &stats.exporter {
        ensure!(
            matches!(exporter.last_error.as_deref(), None | Some(REDACTED)),
            "unexpected diagnostics in public telemetry"
        );
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        driver::TelemetryRejection,
        events::{JsonPosition, RejectionReason},
        process::{OutputStats, StreamKind},
        room::ReceiverStats,
        telemetry::ExportStats,
    };
    use capnp::message::TypedBuilder;
    use serde_json::json;

    #[test]
    fn preserves_counters_and_rejection_metadata_without_sending_collector_errors() -> Result<()> {
        let secret = "private collector address";
        let mut value = TelemetryStats {
            statistics_error: Some(secret.into()),
            rpc: crate::rpc::EventHub::default()
                .stats()
                .into_iter()
                .map(|(kind, stats)| (kind.to_owned(), stats))
                .collect(),
            exporter: Some(ExportStats {
                failed: 2,
                last_error: Some(secret.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        value.streams.source_gaps = u64::MAX;
        value.rpc.get_mut("logs").unwrap().byte_full = 3;
        value.local_output.pending_bytes = 128;
        value.processes.insert(
            "Master".into(),
            OutputStats {
                dropped: [1, 2, 3, 4],
                oversized: [5, 6, 7, 8],
                read_errors: [9, 10, 11, 12],
            },
        );
        value.receivers.insert(
            "Master".into(),
            ReceiverStats {
                rejections: [(RejectionReason::JsonEof, 1)].into(),
                last_rejection: Some(TelemetryRejection {
                    source: StreamKind::Reply,
                    bytes: Some(0),
                    reason: RejectionReason::JsonEof,
                    position: Some(JsonPosition { line: 1, column: 0 }),
                }),
            },
        );
        let mut message = TypedBuilder::<value::Owned>::new_default();
        write_stats(message.init_root(), &value)?;
        let bytes = capnp::serialize::write_message_to_words(message.borrow_inner());
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
        );
        let decoded = read_stats(message.get_root_as_reader()?)?;
        let mut expected = serde_json::to_value(value)?;
        expected["statistics_error"] = REDACTED.into();
        expected["exporter"]["last_error"] = REDACTED.into();
        assert_eq!(serde_json::to_value(decoded)?, expected);
        Ok(())
    }

    #[test]
    fn rejects_invalid_names_counters_and_private_diagnostics() -> Result<()> {
        let mut message = TypedBuilder::<value::Owned>::new_default();
        for (field, invalid) in [
            ("statistics_error", json!("private")),
            ("rpc", json!({"other": crate::rpc::StreamStats::default()})),
            ("processes", json!({"../Master": OutputStats::default()})),
            ("receivers", json!({"mods": {"rejections": {}}})),
            (
                "exporter",
                json!(ExportStats {
                    last_error: Some("private".into()),
                    ..Default::default()
                }),
            ),
            (
                "streams",
                json!({"source_gaps": -1, "relay_dropped": 0, "observation_failed": 0}),
            ),
        ] {
            let mut stats = json!(TelemetryStats::default());
            stats[field] = invalid;
            write_dynamic(message.init_root(), &stats, MAX_OUTCOME)?;
            assert!(
                read_stats(message.get_root_as_reader()?).is_err(),
                "{field}"
            );
        }
        Ok(())
    }
}

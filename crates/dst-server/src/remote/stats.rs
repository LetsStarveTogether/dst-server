use std::collections::BTreeMap;

use anyhow::{Result, ensure};

use super::{REDACTED, text};
use crate::{
    configuration::validate_shard_name,
    driver::TelemetryRejection,
    events::{JsonPosition, RejectionReason},
    host_stats_capnp as wire,
    process::{OutputStats, StreamKind},
    room::{ReceiverStats, StreamLoss},
    rpc::StreamStats,
    status::TelemetryStats,
    telemetry::{ExportStats, LocalOutputStats},
};

wire_enum!(
    StreamKind,
    wire::ProcessStream,
    Reply,
    Lifecycle,
    Stdout,
    Stderr
);
wire_enum!(
    RejectionReason,
    wire::RejectionReason,
    Length,
    JsonEof,
    JsonSyntax,
    JsonData,
    JsonIo,
    Complexity,
    Schema,
    Nonce,
    Generation,
    Sequence
);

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

fn write_rejection(mut out: wire::telemetry_rejection::Builder<'_>, value: &TelemetryRejection) {
    out.set_source(value.source.into());
    out.set_reason(value.reason.into());
    if let Some(bytes) = value.bytes {
        out.reborrow().init_bytes().set_value(bytes as u64);
    }
    if let Some(position) = &value.position {
        let mut pos = out.init_position();
        pos.set_line(position.line as u64);
        pos.set_column(position.column as u64);
    }
}

fn read_rejection(reader: wire::telemetry_rejection::Reader<'_>) -> Result<TelemetryRejection> {
    Ok(TelemetryRejection {
        source: reader.get_source()?.into(),
        reason: reader.get_reason()?.into(),
        bytes: if reader.has_bytes() {
            Some(reader.get_bytes()?.get_value().try_into()?)
        } else {
            None
        },
        position: if reader.has_position() {
            let pos = reader.get_position()?;
            Some(JsonPosition {
                line: pos.get_line().try_into()?,
                column: pos.get_column().try_into()?,
            })
        } else {
            None
        },
    })
}

fn write_exporter(mut out: wire::export_stats::Builder<'_>, value: &ExportStats) {
    out.set_accepted(value.accepted);
    out.set_exported(value.exported);
    out.set_rejected(value.rejected);
    out.set_failed(value.failed);
    out.set_timed_out(value.timed_out);
    out.set_shutdown_dropped(value.shutdown_dropped);
    out.set_invalid(value.invalid);
    out.set_too_large(value.too_large);
    out.set_queue_full(value.queue_full);
    out.set_queue_bytes_full(value.queue_bytes_full);
    out.set_closed_dropped(value.closed_dropped);
    out.set_retries(value.retries);
    out.set_pending_records(value.pending_records as u64);
    out.set_pending_bytes(value.pending_bytes as u64);
    out.set_closed(value.closed);
    out.set_has_last_error(value.last_error.is_some());
}

fn read_exporter(reader: wire::export_stats::Reader<'_>) -> Result<ExportStats> {
    Ok(ExportStats {
        accepted: reader.get_accepted(),
        exported: reader.get_exported(),
        rejected: reader.get_rejected(),
        failed: reader.get_failed(),
        timed_out: reader.get_timed_out(),
        shutdown_dropped: reader.get_shutdown_dropped(),
        invalid: reader.get_invalid(),
        too_large: reader.get_too_large(),
        queue_full: reader.get_queue_full(),
        queue_bytes_full: reader.get_queue_bytes_full(),
        closed_dropped: reader.get_closed_dropped(),
        retries: reader.get_retries(),
        pending_records: reader.get_pending_records().try_into()?,
        pending_bytes: reader.get_pending_bytes().try_into()?,
        closed: reader.get_closed(),
        last_error: reader.get_has_last_error().then(|| REDACTED.to_owned()),
    })
}

pub(super) fn write_stats(
    mut out: wire::telemetry_stats::Builder<'_>,
    value: &TelemetryStats,
) -> Result<()> {
    let mut streams = out.reborrow().init_streams();
    streams.set_source_gaps(value.streams.source_gaps);
    streams.set_relay_dropped(value.streams.relay_dropped);
    streams.set_observation_failed(value.streams.observation_failed);

    let mut rpc = out.reborrow().init_rpc(value.rpc.len().try_into()?);
    for (index, (kind, stats)) in (0..).zip(&value.rpc) {
        let mut entry = rpc.reborrow().get(index);
        entry.set_kind(kind.parse()?);
        entry.set_accepted(stats.accepted);
        entry.set_invalid(stats.invalid);
        entry.set_too_large(stats.too_large);
        entry.set_byte_full(stats.byte_full);
        entry.set_pending_records(stats.pending_records as u64);
        entry.set_pending_bytes(stats.pending_bytes as u64);
        entry.set_closed(stats.closed);
    }

    let mut local = out.reborrow().init_local_output();
    let stats = &value.local_output;
    local.set_queued_records(stats.queued_records as u64);
    local.set_pending_records(stats.pending_records as u64);
    local.set_pending_bytes(stats.pending_bytes as u64);
    local.set_closed(stats.closed);
    local.set_accepted(stats.accepted);
    local.set_written(stats.written);
    local.set_dropped(stats.dropped);
    local.set_queue_full(stats.queue_full);
    local.set_byte_full(stats.byte_full);
    local.set_closed_dropped(stats.closed_dropped);
    local.set_write_failed(stats.write_failed);

    let mut processes = out
        .reborrow()
        .init_processes(value.processes.len().try_into()?);
    for (index, (shard, stats)) in (0..).zip(&value.processes) {
        let mut entry = processes.reborrow().get(index);
        entry.set_shard(shard.as_str());
        write_counters(entry.reborrow().init_dropped(), stats.dropped);
        write_counters(entry.reborrow().init_oversized(), stats.oversized);
        write_counters(entry.init_read_errors(), stats.read_errors);
    }

    let mut receivers = out
        .reborrow()
        .init_receivers(value.receivers.len().try_into()?);
    for (index, (shard, stats)) in (0..).zip(&value.receivers) {
        let mut entry = receivers.reborrow().get(index);
        entry.set_shard(shard.as_str());
        let mut counts = entry
            .reborrow()
            .init_rejections(stats.rejections.len().try_into()?);
        for (i, (&reason, &count)) in (0..).zip(&stats.rejections) {
            let mut item = counts.reborrow().get(i);
            item.set_reason(reason.into());
            item.set_count(count);
        }
        if let Some(last) = &stats.last_rejection {
            write_rejection(entry.init_last_rejection(), last);
        }
    }
    if let Some(exporter) = &value.exporter {
        write_exporter(out.init_exporter(), exporter);
    }
    Ok(())
}

pub(super) fn read_stats(reader: wire::telemetry_stats::Reader<'_>) -> Result<TelemetryStats> {
    ensure!(
        reader.has_streams()
            && reader.has_rpc()
            && reader.has_local_output()
            && reader.has_processes()
            && reader.has_receivers(),
        "incomplete telemetry statistics"
    );
    let mut rpc = BTreeMap::new();
    for entry in reader.get_rpc()? {
        let kind = entry.get_kind()?.as_str().to_owned();
        let stats = StreamStats {
            accepted: entry.get_accepted(),
            invalid: entry.get_invalid(),
            too_large: entry.get_too_large(),
            byte_full: entry.get_byte_full(),
            pending_records: entry.get_pending_records().try_into()?,
            pending_bytes: entry.get_pending_bytes().try_into()?,
            closed: entry.get_closed(),
        };
        ensure!(rpc.insert(kind, stats).is_none(), "duplicate RPC stream");
    }

    let mut processes = BTreeMap::new();
    for entry in reader.get_processes()? {
        ensure!(
            entry.has_dropped() && entry.has_oversized() && entry.has_read_errors(),
            "incomplete process statistics"
        );
        let shard = text(entry.get_shard())?;
        validate_shard_name(&shard)?;
        let stats = OutputStats {
            dropped: read_counters(entry.get_dropped()?),
            oversized: read_counters(entry.get_oversized()?),
            read_errors: read_counters(entry.get_read_errors()?),
        };
        ensure!(
            processes.insert(shard, stats).is_none(),
            "duplicate process statistics"
        );
    }

    let mut receivers = BTreeMap::new();
    for entry in reader.get_receivers()? {
        ensure!(entry.has_rejections(), "missing telemetry rejection counts");
        let shard = text(entry.get_shard())?;
        validate_shard_name(&shard)?;
        let mut rejections = BTreeMap::new();
        for item in entry.get_rejections()? {
            let reason = item.get_reason()?.into();
            ensure!(
                rejections.insert(reason, item.get_count()).is_none(),
                "duplicate rejection reason"
            );
        }
        let stats = ReceiverStats {
            rejections,
            last_rejection: entry
                .has_last_rejection()
                .then(|| read_rejection(entry.get_last_rejection()?))
                .transpose()?,
        };
        ensure!(
            receivers.insert(shard, stats).is_none(),
            "duplicate receiver statistics"
        );
    }

    let streams = reader.get_streams()?;
    let local = reader.get_local_output()?;
    Ok(TelemetryStats {
        streams: StreamLoss {
            source_gaps: streams.get_source_gaps(),
            relay_dropped: streams.get_relay_dropped(),
            observation_failed: streams.get_observation_failed(),
        },
        rpc,
        local_output: LocalOutputStats {
            queued_records: local.get_queued_records().try_into()?,
            pending_records: local.get_pending_records().try_into()?,
            pending_bytes: local.get_pending_bytes().try_into()?,
            closed: local.get_closed(),
            accepted: local.get_accepted(),
            written: local.get_written(),
            dropped: local.get_dropped(),
            queue_full: local.get_queue_full(),
            byte_full: local.get_byte_full(),
            closed_dropped: local.get_closed_dropped(),
            write_failed: local.get_write_failed(),
        },
        processes,
        receivers,
        exporter: reader
            .has_exporter()
            .then(|| read_exporter(reader.get_exporter()?))
            .transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::TypedBuilder;

    #[test]
    fn preserves_counters_and_rejection_metadata_without_sending_collector_errors() -> Result<()> {
        let secret = "private collector address";
        let mut value = TelemetryStats {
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
                rejections: BTreeMap::from([(RejectionReason::JsonEof, 1)]),
                last_rejection: Some(TelemetryRejection {
                    source: StreamKind::Reply,
                    bytes: Some(0),
                    reason: RejectionReason::JsonEof,
                    position: Some(JsonPosition { line: 1, column: 0 }),
                }),
            },
        );
        let mut message = TypedBuilder::<wire::telemetry_stats::Owned>::new_default();
        write_stats(message.init_root(), &value)?;
        let bytes = capnp::serialize::write_message_to_words(message.borrow_inner());
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
        );
        let decoded = read_stats(message.get_root_as_reader()?)?;
        let mut expected = serde_json::to_value(value)?;
        expected["exporter"]["last_error"] = REDACTED.into();
        assert_eq!(serde_json::to_value(decoded)?, expected);
        Ok(())
    }

    #[test]
    fn rejects_duplicate_streams_and_rejection_reasons() -> Result<()> {
        let mut message = TypedBuilder::<wire::telemetry_stats::Owned>::new_default();
        write_stats(message.init_root(), &TelemetryStats::default())?;
        message.get_root()?.init_rpc(2);
        assert!(read_stats(message.get_root_as_reader()?).is_err());
        write_stats(message.init_root(), &TelemetryStats::default())?;
        let mut receiver = message.get_root()?.init_receivers(1).get(0);
        receiver.set_shard("Master");
        receiver.init_rejections(2);
        assert!(read_stats(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}

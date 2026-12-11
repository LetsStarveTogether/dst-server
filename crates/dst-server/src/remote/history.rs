//! Journal queries and pages share the local history reader's selection and record checks.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail, ensure};
use chrono::DateTime;

use super::{
    MAX_REPLY,
    control::{read_timestamp, write_timestamp},
    optional_text, text,
};
use crate::{
    events::EVENT_NAMES,
    history::{
        EventFilter, HistoryCheckpoint, HistoryPage, HistoryQuery, HistoryReader, HistorySelection,
        JournalObservation, JournalPosition, RejectedEntry, Rejection, decode_record, room_number,
    },
    host_history_capnp as wire,
    model::MAX_REQUEST_BYTES,
    rooms::MAX_ROOM_SLOT,
    rpc::codec::{Budget, read_value_with_budget, write_value},
};

wire_enum!(
    Rejection,
    wire::Rejection,
    InvalidEnvelope,
    InvalidIdentity,
    InvalidGameplay,
    InvalidCoverage,
    UnsupportedSchema
);

fn write_strings(mut out: capnp::text_list::Builder<'_>, values: &BTreeSet<String>) {
    for (index, value) in (0..).zip(values) {
        out.set(index, value.as_str());
    }
}

fn read_strings(input: capnp::text_list::Reader<'_>, max: usize) -> Result<BTreeSet<String>> {
    ensure!(input.len() as usize <= max, "history set too large");
    let mut values = BTreeSet::new();
    for value in input {
        ensure!(values.insert(text(value)?), "duplicate history set member");
    }
    Ok(values)
}

fn write_selection(
    mut out: wire::history_selection::Builder<'_>,
    value: &HistorySelection,
) -> Result<()> {
    value.validate()?;
    let mut rooms = out.reborrow().init_rooms(value.rooms.len().try_into()?);
    for (index, &room) in (0..).zip(&value.rooms) {
        rooms.set(index, room);
    }
    write_timestamp(out.reborrow().init_since(), value.since);
    write_timestamp(out.reborrow().init_until(), value.until);
    out.set_user(value.user);
    if let Some(namespace) = &value.namespace {
        out.set_namespace(namespace.as_str());
    }
    out.set_coverage_only(value.coverage_only);
    let mut filter = out.init_filter();
    let EventFilter {
        events,
        shards,
        userid,
    } = &value.filter;
    write_strings(
        filter.reborrow().init_events(events.len().try_into()?),
        events,
    );
    write_strings(
        filter.reborrow().init_shards(shards.len().try_into()?),
        shards,
    );
    if let Some(userid) = userid {
        filter.set_userid(userid.as_str());
    }
    Ok(())
}

fn read_selection(input: wire::history_selection::Reader<'_>) -> Result<HistorySelection> {
    ensure!(
        input.has_rooms() && input.has_since() && input.has_until() && input.has_filter(),
        "incomplete history selection"
    );
    let selected = input.get_rooms()?;
    ensure!(
        selected.len() <= u32::from(MAX_ROOM_SLOT) + 1,
        "too many rooms"
    );
    let mut rooms = BTreeSet::new();
    for room in selected {
        ensure!(rooms.insert(room), "duplicate history room");
    }
    let filter = input.get_filter()?;
    ensure!(
        filter.has_events() && filter.has_shards(),
        "incomplete event filter"
    );
    let selection = HistorySelection {
        rooms,
        since: read_timestamp(input.get_since()?)?,
        until: read_timestamp(input.get_until()?)?,
        user: input.get_user(),
        namespace: optional_text(input.has_namespace(), input.get_namespace())?,
        coverage_only: input.get_coverage_only(),
        filter: EventFilter {
            events: read_strings(filter.get_events()?, EVENT_NAMES.len())?,
            shards: read_strings(
                filter.get_shards()?,
                MAX_REQUEST_BYTES / size_of::<String>(),
            )?,
            userid: optional_text(filter.has_userid(), filter.get_userid())?,
        },
    };
    selection.validate()?;
    Ok(selection)
}

fn write_checkpoint(mut out: wire::history_checkpoint::Builder<'_>, value: &HistoryCheckpoint) {
    out.set_scope(value.scope.as_str());
    if let Some(cursor) = &value.cursor {
        out.set_cursor(cursor.as_str());
    }
}

fn read_cursor(input: capnp::Result<capnp::text::Reader<'_>>) -> Result<String> {
    let cursor = text(input)?;
    ensure!(
        !cursor.is_empty() && !cursor.contains(['\0', '\r', '\n']),
        "invalid history cursor"
    );
    Ok(cursor)
}

fn read_checkpoint(input: wire::history_checkpoint::Reader<'_>) -> Result<HistoryCheckpoint> {
    let scope = text(input.get_scope())?;
    ensure!(!scope.is_empty(), "missing checkpoint scope");
    Ok(HistoryCheckpoint {
        scope,
        cursor: input
            .has_cursor()
            .then(|| read_cursor(input.get_cursor()))
            .transpose()?,
    })
}

pub(super) fn write_query(
    mut out: wire::history_query::Builder<'_>,
    value: &HistoryQuery,
) -> Result<()> {
    ensure!(value.page_size > 0, "history requires a positive page size");
    write_selection(out.reborrow().init_selection(), &value.selection)?;
    out.set_page_size(value.page_size.try_into()?);
    match &value.checkpoint {
        None => out.set_first(()),
        Some(checkpoint) => write_checkpoint(out.init_checkpoint(), checkpoint),
    }
    Ok(())
}

pub(super) fn read_query(input: wire::history_query::Reader<'_>) -> Result<HistoryQuery> {
    use wire::history_query::Which;
    ensure!(input.has_selection(), "missing history selection");
    let checkpoint = match input.which()? {
        Which::First(()) => None,
        Which::Cursor(_) => bail!("history requires a checkpoint to resume"),
        Which::Checkpoint(checkpoint) => Some(read_checkpoint(checkpoint?)?),
    };
    let page_size = input.get_page_size().try_into()?;
    ensure!(page_size > 0, "history requires a positive page size");
    Ok(HistoryQuery {
        selection: read_selection(input.get_selection()?)?,
        checkpoint,
        page_size,
    })
}

fn write_reader(mut out: wire::history_reader::Builder<'_>, value: &HistoryReader) -> Result<()> {
    out.set_host_id(value.host_id.as_str());
    out.set_host_id_kind(match value.host_id_kind {
        "machine_id" => wire::HostIdKind::MachineId,
        "boot_id" => wire::HostIdKind::BootId,
        _ => bail!("unknown history host ID kind"),
    });
    out.set_effective_uid(value.effective_uid);
    out.set_effective_gid(value.effective_gid);
    out.set_executable(value.executable.as_str());
    let mut groups = out.init_groups(value.groups.len().try_into()?);
    for (index, &group) in (0..).zip(&value.groups) {
        groups.set(index, group);
    }
    Ok(())
}

fn read_reader(input: wire::history_reader::Reader<'_>) -> Result<HistoryReader> {
    ensure!(
        input.has_host_id() && input.has_executable() && input.has_groups(),
        "incomplete history reader"
    );
    let ids = input.get_groups()?;
    ensure!(ids.len() <= 65_536, "too many supplementary groups");
    let mut groups = BTreeSet::new();
    for id in ids {
        ensure!(groups.insert(id), "duplicate history reader group");
    }
    Ok(HistoryReader {
        host_id: text(input.get_host_id())?,
        host_id_kind: match input.get_host_id_kind()? {
            wire::HostIdKind::MachineId => "machine_id",
            wire::HostIdKind::BootId => "boot_id",
        },
        effective_uid: input.get_effective_uid(),
        effective_gid: input.get_effective_gid(),
        groups,
        executable: text(input.get_executable())?,
    })
}

fn write_position(mut out: wire::journal_position::Builder<'_>, value: &JournalPosition) {
    out.set_unit(value.unit.as_str());
    out.set_cursor(value.cursor.as_str());
    out.set_receipt_timestamp_us(value.receipt_timestamp_us);
}

fn read_position(
    input: wire::journal_position::Reader<'_>,
    selection: &HistorySelection,
    visible_units: &BTreeSet<String>,
) -> Result<JournalPosition> {
    let unit = text(input.get_unit())?;
    let receipt_timestamp_us = input.get_receipt_timestamp_us();
    let time = DateTime::from_timestamp_micros(receipt_timestamp_us.try_into()?)
        .context("invalid journal receipt time")?;
    ensure!(
        visible_units.contains(&unit) && (selection.since..selection.until).contains(&time),
        "journal position outside history selection"
    );
    Ok(JournalPosition {
        unit,
        cursor: read_cursor(input.get_cursor())?,
        receipt_timestamp_us,
    })
}

fn write_observation(
    mut out: wire::journal_observation::Builder<'_>,
    entry: JournalObservation,
    budget: &mut Budget,
) -> Result<()> {
    write_position(out.reborrow().init_position(), &entry.position);
    let record = entry.observation.into_record();
    write_value(out.init_record(), &record, budget, 0)?;
    Ok(())
}

fn read_observation(
    input: wire::journal_observation::Reader<'_>,
    selection: &HistorySelection,
    visible_units: &BTreeSet<String>,
    budget: &mut Budget,
) -> Result<JournalObservation> {
    ensure!(
        input.has_position() && input.has_record(),
        "incomplete history observation"
    );
    let position = read_position(input.get_position()?, selection, visible_units)?;
    let record = read_value_with_budget(input.get_record()?, budget, 0)?;
    // The Host supplies an empty resource for older local records that omit it.
    ensure!(record.get("resource").is_some(), "missing history resource");
    let Ok(Some(observation)) = decode_record(record, &selection.filter, selection.coverage_only)
    else {
        bail!("invalid or unselected history record");
    };
    Ok(JournalObservation {
        position,
        observation,
    })
}

fn check_counts(observations: u32, rejections: u32, candidates: u64) -> Result<()> {
    ensure!(
        u64::from(observations) + u64::from(rejections) <= candidates,
        "more history entries than candidates"
    );
    // Compact Cap'n Proto lists can expand to many default structs when collected.
    ensure!(
        u64::from(observations) * size_of::<JournalObservation>() as u64
            + u64::from(rejections) * size_of::<RejectedEntry>() as u64
            <= MAX_REPLY as u64,
        "history page too large"
    );
    Ok(())
}

pub(super) fn write_page(
    mut out: wire::history_page::Builder<'_>,
    value: HistoryPage,
) -> Result<()> {
    let candidates = value.candidates_read.try_into()?;
    let observation_count = value.observations.len().try_into()?;
    let rejection_count = value.rejections.len().try_into()?;
    check_counts(observation_count, rejection_count, candidates)?;
    write_reader(out.reborrow().init_reader(), &value.reader)?;
    write_selection(out.reborrow().init_selection(), &value.selection)?;
    let mut budget = Budget::new(MAX_REPLY);
    let mut observations = out.reborrow().init_observations(observation_count);
    for (index, entry) in (0..).zip(value.observations) {
        write_observation(observations.reborrow().get(index), entry, &mut budget)?;
    }
    let mut rejections = out.reborrow().init_rejections(rejection_count);
    for (index, entry) in (0..).zip(&value.rejections) {
        let mut rejection = rejections.reborrow().get(index);
        rejection.set_reason(entry.reason.into());
        write_position(rejection.init_position(), &entry.position);
    }
    write_strings(
        out.reborrow()
            .init_visible_units(value.visible_units.len().try_into()?),
        &value.visible_units,
    );
    out.set_candidates_read(candidates);
    write_checkpoint(out.reborrow().init_checkpoint(), &value.checkpoint);
    out.set_has_more(value.has_more);
    out.set_diagnostics(value.diagnostics.as_str());
    out.set_diagnostics_truncated(value.diagnostics_truncated);
    Ok(())
}

pub(super) fn read_page(input: wire::history_page::Reader<'_>) -> Result<HistoryPage> {
    ensure!(
        input.has_reader()
            && input.has_selection()
            && input.has_observations()
            && input.has_rejections()
            && input.has_visible_units()
            && input.has_checkpoint()
            && input.has_diagnostics(),
        "incomplete history page"
    );
    let selection = read_selection(input.get_selection()?)?;
    let visible_units = read_strings(input.get_visible_units()?, selection.rooms.len())?;
    ensure!(
        visible_units
            .iter()
            .all(|unit| room_number(unit).is_some_and(|room| selection.rooms.contains(&room))),
        "visible unit outside history selection"
    );
    let checkpoint = read_checkpoint(input.get_checkpoint()?)?;
    let candidates = input.get_candidates_read();
    ensure!(
        (candidates == 0 && !input.get_has_more() || candidates > 0 && checkpoint.cursor.is_some())
            && visible_units.len() as u64 <= candidates,
        "inconsistent history page"
    );
    let observations = input.get_observations()?;
    let rejections = input.get_rejections()?;
    check_counts(observations.len(), rejections.len(), candidates)?;
    let mut budget = Budget::new(MAX_REPLY);
    let observations = observations
        .iter()
        .map(|entry| read_observation(entry, &selection, &visible_units, &mut budget))
        .collect::<Result<_>>()?;
    let rejections = rejections
        .iter()
        .map(|entry| {
            ensure!(entry.has_position(), "missing rejected history position");
            Ok(RejectedEntry {
                position: read_position(entry.get_position()?, &selection, &visible_units)?,
                reason: entry.get_reason()?.into(),
            })
        })
        .collect::<Result<_>>()?;
    Ok(HistoryPage {
        reader: read_reader(input.get_reader()?)?,
        selection,
        observations,
        rejections,
        visible_units,
        candidates_read: candidates.try_into()?,
        after: None,
        checkpoint,
        has_more: input.get_has_more(),
        diagnostics: text(input.get_diagnostics())?,
        diagnostics_truncated: input.get_diagnostics_truncated(),
    })
}

pub(super) fn check_page(query: &HistoryQuery, page: &HistoryPage) -> Result<()> {
    // The server chooses the system or user journal from its own service configuration.
    let mut expected = query.selection.clone();
    expected.user = page.selection.user;
    ensure!(expected == page.selection, "unexpected history selection");
    ensure!(
        page.candidates_read <= query.page_size,
        "unexpected history page size"
    );
    let cursor = if let Some(checkpoint) = &query.checkpoint {
        ensure!(
            checkpoint.scope == page.checkpoint.scope,
            "history reader changed"
        );
        checkpoint.cursor.as_deref()
    } else {
        None
    };
    ensure!(
        (page.candidates_read == 0) == (cursor == page.checkpoint.cursor.as_deref()),
        "history cursor did not match progress"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{
        driver::{DriverEvent, DriverEventKind},
        events::{self, GameEvent},
        history::COVERAGE,
        telemetry::LogEvent,
    };
    use capnp::message::TypedBuilder;
    use serde_json::{Value, json};

    use super::*;

    fn position(cursor: &str) -> JournalPosition {
        JournalPosition {
            unit: "dst-000.service".into(),
            cursor: cursor.into(),
            receipt_timestamp_us: 1,
        }
    }

    fn game_record(event: GameEvent) -> Result<Value> {
        let source = DriverEvent {
            id: event.nonce.clone(),
            shard: "Forest".into(),
            nonce: event.nonce.clone(),
            generation: Some(event.generation.0),
            observed_timestamp_ns: 1,
            kind: DriverEventKind::Telemetry(Box::new(event)),
        };
        let mut log = json!(LogEvent::from_driver(source, "000")?);
        log["resource"] = json!({});
        Ok(log)
    }

    #[test]
    fn every_lua_event_round_trips_through_the_wire() -> Result<()> {
        let output = std::process::Command::new("luajit")
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .args([
                "tests/lua/event_contract.lua",
                ".",
                "dst-scripts/scripts",
                "both",
            ])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut selection = query()?.selection;
        selection.filter = EventFilter::default();
        let units = BTreeSet::from([position("one").unit]);
        let mut seen = BTreeSet::new();
        for frame in output
            .stdout
            .split(|b| *b == b'\n')
            .filter_map(|line| line.strip_prefix(b"DST_OTEL|"))
        {
            let event = events::parse(frame)?;
            seen.insert(event.body.name());
            let log = game_record(event)?;
            let entry = JournalObservation {
                position: position("one"),
                observation: decode_record(log.clone(), &selection.filter, false)
                    .unwrap()
                    .unwrap(),
            };
            let mut message = TypedBuilder::<wire::journal_observation::Owned>::new_default();
            write_observation(message.init_root(), entry, &mut Budget::new(MAX_REPLY))?;
            let bytes = capnp::serialize::write_message_to_words(message.borrow_inner());
            let reader = capnp::serialize::read_message(&bytes[..], Default::default())?;
            let decoded = read_observation(
                reader.get_root()?,
                &selection,
                &units,
                &mut Budget::new(MAX_REPLY),
            )?;
            assert_eq!(decoded.observation.into_record(), log);
        }
        assert_eq!(seen, EVENT_NAMES.iter().copied().collect());
        Ok(())
    }

    #[test]
    fn gameplay_obeys_the_producer_schema_and_byte_limit() -> Result<()> {
        let event = json!({
            "event":"dst.player.public_chat", "nonce":"01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "generation":0, "session_id":null, "seq":1, "tick":0, "monotonic_ms":0, "cycle":null,
            "data":{"userid":null, "name":null, "prefab":null, "emote":false, "message":""}
        });
        let remaining = events::MAX_EVENT_BYTES - serde_json::to_vec(&event)?.len();
        let mut log = game_record(events::validate(&event)?)?;
        let mut selection = query()?.selection;
        selection.filter = EventFilter::default();
        let units = BTreeSet::from([position("one").unit]);
        for (seq, extra, valid) in [(0, 0, false), (1, 0, true), (1, 1, false)] {
            log["attributes"]["dst.event.sequence"] = seq.into();
            log["body"]["message"] = "x".repeat(remaining + extra).into();
            let mut message = TypedBuilder::<wire::journal_observation::Owned>::new_default();
            let mut out = message.init_root();
            write_position(out.reborrow().init_position(), &position("one"));
            write_value(out.init_record(), &log, &mut Budget::new(MAX_REPLY), 0)?;
            let decoded = read_observation(
                message.get_root_as_reader()?,
                &selection,
                &units,
                &mut Budget::new(MAX_REPLY),
            );
            assert_eq!(decoded.is_ok(), valid);
        }
        Ok(())
    }

    fn query() -> Result<HistoryQuery> {
        Ok(serde_json::from_value(json!({
            "selection": {
                "rooms": [0, 299],
                "since": "1970-01-01T00:00:00.000000001Z",
                "until": "2400-01-01T00:00:00.123456789Z",
                "namespace": "game",
                "filter": {"events": ["dst.player.item_deployed"], "shards": ["Forest"], "userid": "KU_树"}
            },
            "checkpoint": {"scope": "reader", "cursor": "prior"},
            "page_size": 3,
        }))?)
    }

    #[test]
    fn query_preserves_nanoseconds_and_rejects_ambiguous_selections() -> Result<()> {
        let value = query()?;
        let mut message = TypedBuilder::<wire::history_query::Owned>::new_default();
        write_query(message.init_root(), &value)?;
        assert_eq!(
            json!(read_query(message.get_root_as_reader()?)?),
            json!(value)
        );

        message.get_root()?.get_selection()?.get_rooms()?.set(1, 0);
        assert!(read_query(message.get_root_as_reader()?).is_err());
        write_query(message.init_root(), &value)?;
        message.get_root()?.get_selection()?.init_filter();
        assert!(read_query(message.get_root_as_reader()?).is_err());
        Ok(())
    }

    #[test]
    fn page_preserves_exact_records_and_rejects_invalid_or_unselected_ones() -> Result<()> {
        let selection = query()?.selection;
        let mut game = json!({
            "event_name":"dst.player.item_deployed", "observed_timestamp_ns":u64::MAX,
            "attributes":{
                "log.record.uid":"01ARZ3NDEKTSV4RRFFQ69G5FAV", "dst.cluster.name":"000",
                "dst.shard.name":"Forest", "dst.game.attempt.id":"01ARZ3NDEKTSV4RRFFQ69G5FAV",
                "dst.runtime.generation":0, "dst.event.sequence":1, "dst.session.id":null,
                "dst.tick":0, "dst.monotonic_ms":1, "dst.world.cycle":0,
                "custom":[null, u64::MAX, {"ratio":0.25}]
            },
            "body":{
                "player":{"userid":"KU_树","guid":1,"prefab":"wilson"}, "item":"pinecone",
                "position":serde_json::from_str::<Value>(
                    r#"{"x":123456789012345678901234567890,"y":-0.0,"z":0.12345678901234567890123456789}"#
                )?
            }
        });
        let mut coverage = game.clone();
        coverage["event_name"] = COVERAGE.into();
        coverage["resource"] = json!({"service.instance.id":"agent"});
        coverage["body"] = json!({
            "recording":{"statistics":true,"game_logs":true}, "telemetry_status":"degraded",
            "capabilities":{"chat":"unsupported"}, "faults":{"chat":"callback_failed"},
            "revision":u64::MAX, "errors":1, "play_queue_dropped":3,
            "last_error":{"stage":"chat","message":"callback_failed","count":1,"revision":2},
            "shard_loss":{"telemetry_gaps":1,"invalid_telemetry":2,"generation_rejected":3,
                "sequence_rejected":4,"reply_dropped":5,"relay_dropped":6},
            "room_loss":{"stdout_dropped":u64::MAX}
        });
        game["severity_text"] = "info".into();
        game["trace_id"] = "a".repeat(32).into();
        game["span_id"] = "b".repeat(16).into();
        game["trace_flags"] = 1.into();
        let observations = [("one", game.clone()), ("two", coverage.clone())]
            .into_iter()
            .map(|(cursor, value)| JournalObservation {
                position: position(cursor),
                observation: decode_record(value, &selection.filter, false)
                    .unwrap()
                    .unwrap(),
            })
            .collect();
        let page = HistoryPage {
            reader: HistoryReader {
                host_id: "node".into(),
                host_id_kind: "boot_id",
                effective_uid: 1,
                effective_gid: 2,
                groups: BTreeSet::from([1, u32::MAX]),
                executable: "journalctl".into(),
            },
            selection,
            observations,
            rejections: vec![RejectedEntry {
                position: position("three"),
                reason: Rejection::InvalidGameplay,
            }],
            visible_units: BTreeSet::from(["dst-000.service".into()]),
            candidates_read: 3,
            after: None,
            checkpoint: HistoryCheckpoint {
                scope: "reader".into(),
                cursor: Some("three".into()),
            },
            has_more: true,
            diagnostics: "warning".into(),
            diagnostics_truncated: true,
        };
        let mut request = query()?;
        request.selection.user = !page.selection.user;
        check_page(&request, &page)?;
        request.selection.rooms.remove(&299);
        assert!(check_page(&request, &page).is_err());
        request = query()?;
        request.page_size = 2;
        assert!(check_page(&request, &page).is_err());
        request = query()?;
        request
            .checkpoint
            .as_mut()
            .unwrap()
            .cursor
            .clone_from(&page.checkpoint.cursor);
        assert!(check_page(&request, &page).is_err());
        let mut message = TypedBuilder::<wire::history_page::Owned>::new_default();
        let expected = json!(page);
        write_page(message.init_root(), page)?;
        assert_eq!(json!(read_page(message.get_root_as_reader()?)?), expected);

        let mut unselected = game.clone();
        unselected["resource"] = json!({});
        unselected["attributes"]["dst.shard.name"] = "Caves".into();
        let mut invalid_id = coverage.clone();
        invalid_id["attributes"]["log.record.uid"] = "bad".into();
        coverage["body"] = Value::Null;
        for invalid in [game, unselected, invalid_id, coverage] {
            let record = message.get_root()?.get_observations()?.get(0).init_record();
            write_value(record, &invalid, &mut Budget::new(MAX_REPLY), 0)?;
            assert!(read_page(message.get_root_as_reader()?).is_err());
        }
        Ok(())
    }
}

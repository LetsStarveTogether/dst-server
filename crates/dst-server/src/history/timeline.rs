//! Reconcile deliveries from a bounded set of sources while retaining their evidence.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use serde_json::{Value, json};

use super::{
    COVERAGE, HistoryPage, JournalObservation, LiveHistoryBatch, Observation, ObservationBody,
    RoomStream, TelemetryHit, TelemetrySearchResult, room_number,
};
use crate::{Error, Result, RoomId, events::GameEvent};

#[derive(Clone, Copy, Debug)]
pub enum Page<'a> {
    Journal(&'a HistoryPage),
    Live {
        number: u16,
        batch: &'a LiveHistoryBatch,
    },
    Netdata(&'a TelemetrySearchResult),
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "source", content = "row", rename_all = "snake_case")]
pub enum Occurrence<'a> {
    Journal(&'a JournalObservation),
    Live(&'a Observation),
    Netdata(&'a RoomStream, &'a TelemetryHit),
}

impl<'a> Occurrence<'a> {
    fn record(self) -> Option<&'a Observation> {
        match self {
            Self::Journal(row) => Some(&row.observation),
            Self::Live(row) => Some(row),
            Self::Netdata(..) => None,
        }
    }

    fn identity(self) -> (&'a str, u64) {
        match self {
            Self::Netdata(_, hit) => (&hit.uid, hit.record.timestamp_ns),
            Self::Journal(JournalObservation {
                observation: row, ..
            })
            | Self::Live(row) => (&row.uid, row.observed_timestamp_ns),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct TimelineEntry<'a> {
    pub room_id: RoomId,
    pub uid: &'a str,
    pub observed_timestamp_ns: u64,
    pub occurrences: Vec<Occurrence<'a>>,
    pub conflict: bool,
    /// The complete observation, preferring journal evidence. Absent on conflicts and projections.
    pub record: Option<&'a Observation>,
}

#[derive(Debug, Serialize)]
pub struct Timeline<'a> {
    pub since_ns: u64,
    pub until_ns: u64,
    pub entries: Vec<TimelineEntry<'a>>,
    pub incomplete: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct TimelineSummary {
    pub gameplay: usize,
    pub coverage: usize,
    pub projected_only: usize,
    pub conflicts: usize,
    pub incomplete: bool,
}

#[derive(Debug, Default)]
pub struct PlayerActivity {
    pub first_observed_ns: u64,
    pub last_observed_ns: u64,
    pub events: BTreeMap<&'static str, usize>,
    pub roles: BTreeMap<(&'static str, &'static str), usize>,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
pub struct ShardRun<'a> {
    pub room_id: &'a RoomId,
    pub cluster: &'a str,
    pub shard: &'a str,
    pub nonce: &'a str,
    pub generation: u64,
}

impl Timeline<'_> {
    /// Only fixed counters leave the private observation set.
    pub fn public_summary(&self) -> TimelineSummary {
        let mut summary = TimelineSummary {
            incomplete: self.incomplete,
            ..Default::default()
        };
        for entry in &self.entries {
            match entry.record.map(|row| &row.body) {
                Some(ObservationBody::Gameplay { .. }) => summary.gameplay += 1,
                Some(ObservationBody::Coverage { .. }) => summary.coverage += 1,
                None if entry.conflict => summary.conflicts += 1,
                None => summary.projected_only += 1,
            }
        }
        summary
    }

    pub fn gameplay(&self) -> impl Iterator<Item = (&RoomId, &Observation, &GameEvent)> {
        self.entries.iter().filter_map(|entry| {
            let row = entry.record?;
            match &row.body {
                ObservationBody::Gameplay { event } => Some((&entry.room_id, row, event.as_ref())),
                ObservationBody::Coverage { .. } => None,
            }
        })
    }

    pub fn counts(&self) -> BTreeMap<&'static str, usize> {
        let mut counts = BTreeMap::new();
        for (_, _, event) in self.gameplay() {
            *counts.entry(event.body.name()).or_default() += 1;
        }
        counts
    }

    /// A player may have several distinct roles in a single gameplay event.
    pub fn player_activity(&self) -> BTreeMap<(&RoomId, String), PlayerActivity> {
        let mut activity = BTreeMap::new();
        for (room, row, event) in self.gameplay() {
            let name = event.body.name();
            let payload = json!(event.body);
            let mut seen = HashSet::new();
            for &role in crate::events::types::participant_fields(name) {
                let participants = values(&payload["data"], role)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(Value::as_str)
                    .collect::<HashSet<_>>();
                for userid in participants {
                    let player = activity
                        .entry((room, userid.to_owned()))
                        .or_insert_with(|| PlayerActivity {
                            first_observed_ns: row.observed_timestamp_ns,
                            ..Default::default()
                        });
                    *player.roles.entry((name, role)).or_default() += 1;
                    if seen.insert(userid) {
                        *player.events.entry(name).or_default() += 1;
                        player.last_observed_ns = row.observed_timestamp_ns;
                    }
                }
            }
        }
        activity
    }

    /// Each distinct scalar at a path such as `data.players[].userid` counts once per event.
    pub fn count_by(&self, field: &str, event: Option<&str>) -> Result<HashMap<Value, usize>> {
        if !field.split('.').all(|part| {
            let mut key = part.strip_suffix("[]").unwrap_or(part).chars();
            key.next().is_some_and(|c| c.is_alphabetic() || c == '_')
                && key.all(|c| c.is_alphanumeric() || c == '_')
        }) {
            return Err(Error::invalid(
                "field",
                "expected a dotted event field with [] for arrays",
            ));
        }
        let mut counts = HashMap::new();
        for (_, _, game) in self.gameplay() {
            if event.is_some_and(|name| name != game.body.name()) {
                continue;
            }
            let row = json!(game);
            let distinct: HashSet<_> = values(&row, field)
                .unwrap_or_default()
                .into_iter()
                .collect();
            for value in distinct {
                *counts.entry(value.clone()).or_default() += 1;
            }
        }
        Ok(counts)
    }

    /// Game clocks are comparable only within one shard run.
    pub fn replay_by_run(&self) -> BTreeMap<ShardRun<'_>, Vec<&Observation>> {
        let mut runs: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (room, row, event) in self.gameplay() {
            let run = ShardRun {
                room_id: room,
                cluster: &row.cluster,
                shard: &row.shard,
                nonce: &event.nonce,
                generation: event.generation.0,
            };
            runs.entry(run).or_default().push(row);
        }
        for rows in runs.values_mut() {
            rows.sort_by_key(|row| {
                let ObservationBody::Gameplay { event } = &row.body else {
                    unreachable!()
                };
                (event.tick.0, event.monotonic_ms.0, event.seq.0)
            });
        }
        runs
    }

    pub fn projected_only(&self) -> impl Iterator<Item = &TimelineEntry<'_>> {
        self.entries
            .iter()
            .filter(|entry| !entry.conflict && entry.record.is_none())
    }
}

// Missing keys are unknown. A null parent or an empty array has no projected values.
fn values<'a>(value: &'a Value, field: &str) -> Option<Vec<&'a Value>> {
    let mut rows = vec![value];
    for part in field.split('.') {
        let key = part.strip_suffix("[]").unwrap_or(part);
        rows = rows
            .into_iter()
            .filter(|row| !row.is_null())
            .map(|row| row.get(key))
            .collect::<Option<_>>()?;
        if key != part {
            rows = rows
                .into_iter()
                .filter_map(Value::as_array)
                .flatten()
                .collect();
        }
    }
    rows.retain(|row| !row.is_array() && !row.is_object());
    Some(rows)
}

fn same_scalar(value: &Value, text: &str) -> bool {
    match value {
        Value::Bool(flag) => text == if *flag { "true" } else { "false" },
        Value::Number(number) if number.is_f64() => number.as_f64() == text.parse().ok(),
        Value::Number(number) => number.as_str() == text,
        Value::String(value) => value == text,
        _ => true,
    }
}

fn agrees(row: &Value, field: &str, texts: &[&str]) -> bool {
    let event = row.get("event");
    let expected = match field {
        "event_name" => {
            return texts == [event.map_or(COVERAGE, |e| e["event"].as_str().unwrap_or_default())];
        }
        "attributes.dst.shard.name" => Some(&row["shard"]),
        "resource.attributes.dst.cluster.name" => Some(&row["cluster"]),
        _ if let Some(key) = field.strip_prefix("body.") => {
            let Some(mut expected) = values(&event.unwrap_or(row)["data"], key) else {
                return true;
            };
            // Netdata omits nulls, even between elements of the same array.
            expected.retain(|item| !item.is_null());
            return expected.len() == texts.len()
                && expected
                    .into_iter()
                    .zip(texts)
                    .all(|(value, text)| same_scalar(value, text));
        }
        _ if let Some(key) = field.strip_prefix("attributes.") => row["attributes"].get(key),
        _ if let Some(key) = field.strip_prefix("resource.attributes.") => row["resource"].get(key),
        _ => None,
    };
    expected
        .is_none_or(|value| !value.is_null() && texts.len() == 1 && same_scalar(value, texts[0]))
}

/// Shared by both SDKs. Full records exclude delivery-only cursor and receipt fields.
#[doc(hidden)]
pub fn records_conflict<'a>(
    records: impl IntoIterator<Item = Value>,
    projections: impl IntoIterator<Item = (&'a RoomStream, &'a TelemetryHit)>,
) -> bool {
    let mut records = records.into_iter();
    let full = records.next();
    if let Some(first) = &full
        && records.any(|item| item != *first)
    {
        return true;
    }
    let mut when = full
        .as_ref()
        .and_then(|row| row["observed_timestamp_ns"].as_u64());
    let mut known = BTreeMap::new();
    for (source, hit) in projections {
        if *when.get_or_insert(hit.record.timestamp_ns) != hit.record.timestamp_ns {
            return true;
        }
        let mut fields: BTreeMap<_, Vec<&str>> = BTreeMap::new();
        for (key, text) in &hit.record.fields {
            fields.entry(key.as_str()).or_default().push(text);
        }
        for (key, text) in [
            ("event_name", &hit.event_name),
            ("attributes.dst.shard.name", &hit.shard),
            ("attributes.log.record.uid", &hit.uid),
            ("resource.attributes.dst.cluster.name", &source.cluster),
            (
                "resource.attributes.service.instance.id",
                &source.instance_id,
            ),
            ("resource.attributes.service.name", &source.service_name),
            (
                "resource.attributes.service.namespace",
                &source.service_namespace,
            ),
        ] {
            if fields
                .insert(key, vec![text])
                .is_some_and(|values| values.iter().any(|v| v != text))
            {
                return true;
            }
        }
        for (key, values) in fields {
            if known.get(key).is_some_and(|previous| previous != &values)
                || full.as_ref().is_some_and(|row| !agrees(row, key, &values))
            {
                return true;
            }
            known.insert(key, values);
        }
    }
    false
}

/// Merge a finite observation window [since_ns, until_ns) by (room, UID).
pub fn merge_history<'a>(
    pages: impl IntoIterator<Item = (&'a str, Page<'a>)>,
    since_ns: u64,
    until_ns: u64,
) -> Result<Timeline<'a>> {
    if since_ns >= until_ns {
        return Err(Error::invalid(
            "until_ns",
            "expected a positive observation window",
        ));
    }
    let mut groups: BTreeMap<_, Vec<Occurrence<'a>>> = BTreeMap::new();
    let mut incomplete = false;
    let mut pending = HashSet::new();
    let mut resumed = HashSet::new();
    let mut empty = true;
    for (node, page) in pages {
        empty = false;
        crate::remote::validate_node(node)?;
        let mut add = |room: &RoomId, item: Occurrence<'a>| {
            let (uid, _) = item.identity();
            groups.entry((room.clone(), uid)).or_default().push(item);
        };
        match page {
            Page::Journal(page) => {
                incomplete |= !page.rejections.is_empty()
                    || !page.diagnostics.is_empty()
                    || page.diagnostics_truncated;
                let scope = &page.checkpoint.scope;
                resumed.insert((node, scope, &page.after));
                if page.has_more {
                    pending.insert((node, scope, &page.checkpoint.cursor));
                }
                for row in &page.observations {
                    let number = room_number(&row.position.unit)
                        .filter(|number| page.selection.rooms.contains(number))
                        .ok_or_else(|| {
                            Error::invalid("unit", "observation outside journal selection")
                        })?;
                    add(&RoomId::new(node, number)?, Occurrence::Journal(row));
                }
            }
            Page::Live { number, batch } => {
                let room = RoomId::new(node, number)?;
                incomplete |= batch.dropped != 0 || !batch.rejections.is_empty();
                for row in &batch.observations {
                    add(&room, Occurrence::Live(row));
                }
            }
            Page::Netdata(result) => {
                let source = &result.selection.source;
                let room = RoomId::new(node, source.number)?;
                for part in [&result.gameplay, &result.coverage] {
                    incomplete |= part.error.is_some()
                        || part.truncated != Some(false)
                        || part.unverified != 0
                        || part.diagnostics_truncated
                        || !matches!(part.file_status, "observed" | "files_found");
                    for hit in &part.hits {
                        add(&room, Occurrence::Netdata(source, hit));
                    }
                }
            }
        }
    }
    incomplete |= empty || !pending.is_subset(&resumed);
    let mut entries = Vec::with_capacity(groups.len());
    for ((room, uid), occurrences) in groups {
        let Some(observed_timestamp_ns) = occurrences
            .iter()
            .map(|row| row.identity().1)
            .filter(|when| (since_ns..until_ns).contains(when))
            .min()
        else {
            continue;
        };
        let conflict = occurrences.len() > 1
            && records_conflict(
                occurrences
                    .iter()
                    .filter_map(|row| row.record())
                    .map(|row| json!(row)),
                occurrences.iter().filter_map(|row| match row {
                    Occurrence::Netdata(source, hit) => Some((*source, *hit)),
                    _ => None,
                }),
            );
        incomplete |= conflict;
        let record = if conflict {
            None
        } else {
            occurrences
                .iter()
                .find_map(|row| match row {
                    Occurrence::Journal(entry) => Some(&entry.observation),
                    _ => None,
                })
                .or_else(|| occurrences.iter().find_map(|row| row.record()))
        };
        entries.push(TimelineEntry {
            room_id: room,
            uid,
            observed_timestamp_ns,
            occurrences,
            conflict,
            record,
        });
    }
    entries.sort_by(|a, b| {
        (a.observed_timestamp_ns, &a.room_id, a.uid).cmp(&(
            b.observed_timestamp_ns,
            &b.room_id,
            b.uid,
        ))
    });
    Ok(Timeline {
        since_ns,
        until_ns,
        entries,
        incomplete,
    })
}

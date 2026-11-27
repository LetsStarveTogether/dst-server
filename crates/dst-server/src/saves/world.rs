//! Native Rust world snapshot inspection and entity querying.
//!
//! Built directly on `dst-worldgen`'s zero-eval Klei DataDumper scanner so modded saves with
//! `loadstring(...)` or huge entity tables parse fast without running Lua.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use dst_worldgen::{WorldSections, extract_table_fields, parse_lua_json};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{KleiEncoding, SnapshotRef, snapshot};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorldClock {
    pub cycles: u64,
    pub day: u64,
    pub phase: Option<String>,
    pub remaining_in_phase: Option<f64>,
    pub total_in_phase: Option<f64>,
    pub moon_phase_cycle: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorldSeason {
    pub season: Option<String>,
    pub elapsed_days: Option<u64>,
    pub remaining_days: Option<u64>,
    pub total_days: Option<u64>,
    pub mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldSummary {
    pub encoding: KleiEncoding,
    pub shard: Option<String>,
    pub session: Option<String>,
    pub snapshot_id: Option<u64>,
    pub prefab: Option<String>,
    pub build_version: Option<String>,
    pub save_version: Option<f64>,
    pub seed: Option<Value>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub clock: Option<WorldClock>,
    pub season: Option<WorldSeason>,
    pub entity_total: usize,
    pub prefab_counts: BTreeMap<String, usize>,
    pub mods: Vec<String>,
    pub byte_size: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityFilter {
    #[serde(default)]
    pub prefabs: BTreeSet<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub include_data: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedEntity {
    pub prefab: String,
    pub id: Option<u64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub z: Option<f64>,
    #[serde(default)]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityQueryResult {
    pub total_matched: usize,
    pub truncated: bool,
    pub counts_by_prefab: BTreeMap<String, usize>,
    pub entities: Vec<SavedEntity>,
}

/// Inspect a standalone world snapshot (transparently unwrapping `KLEI 1` / `KLEI 1D`).
pub fn parse_world(bytes: &[u8]) -> crate::Result<WorldSummary> {
    Ok(parse_world_inner(bytes, None)?.context("incomplete world snapshot")?)
}

/// Query entities and prefab counts from a standalone world snapshot.
pub fn parse_world_entities(
    bytes: &[u8],
    filter: &EntityFilter,
) -> crate::Result<EntityQueryResult> {
    Ok(parse_world_entities_inner(bytes, None, filter)?.context("incomplete world snapshot")?)
}

fn world_sections<'a>(
    payload: &'a [u8],
    selected: Option<&SnapshotRef>,
) -> Result<(WorldSections<'a>, Option<String>)> {
    let sections = dst_worldgen::parse_world_sections(payload).context("parse world snapshot")?;
    ensure!(
        sections
            .groups
            .get("map")
            .is_some_and(|raw| raw.starts_with(b"{")),
        "missing or invalid world map table"
    );
    let mut session = None;
    if let Some(meta) = sections.groups.get("meta")
        && let [Some(raw)] = extract_table_fields(meta, ["session_identifier"])?
    {
        let value = parse_lua_json(raw)?;
        session = Some(
            value
                .as_str()
                .context("invalid meta.session_identifier")?
                .to_owned(),
        );
    }
    if let Some(selected) = selected {
        selected.check_session(session.as_deref())?;
        session.get_or_insert_with(|| selected.session.clone());
    }
    Ok((sections, session))
}

pub(super) fn parse_world_inner(
    bytes: &[u8],
    selected: Option<&SnapshotRef>,
) -> Result<Option<WorldSummary>> {
    snapshot::parse_complete(bytes, |payload, encoding| {
        let (sections, session) = world_sections(payload, selected)?;
        let [build, version, seed] = match sections.groups.get("meta") {
            Some(raw) => extract_table_fields(raw, ["build_version", "saveversion", "seed"])?,
            None => [None; 3],
        };
        let build_version = build
            .map(parse_lua_json)
            .transpose()?
            .and_then(|value| match value {
                Value::String(s) => Some(s),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            });
        let save_version = version
            .map(parse_lua_json)
            .transpose()?
            .and_then(|v| v.as_f64());
        let seed = seed
            .map(parse_lua_json)
            .transpose()?
            .filter(|v| !v.is_null());
        let [prefab, width, height] =
            extract_table_fields(sections.groups["map"], ["prefab", "width", "height"])?;
        let prefab = prefab
            .map(parse_lua_json)
            .transpose()?
            .and_then(|v| v.as_str().map(str::to_owned));
        let dimension = |raw: Option<&[u8]>| -> Result<_> {
            Ok(raw
                .map(parse_lua_json)
                .transpose()?
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok()))
        };

        let (clock, season) = extract_clock_and_season(&sections);

        let mut mods = Vec::new();
        if let Some(mods_raw) = sections.groups.get("mods")
            && let Ok(Value::Object(map)) = parse_lua_json(mods_raw)
        {
            for (name, cfg) in map {
                let active = cfg.get("active").and_then(Value::as_bool).unwrap_or(true);
                if active {
                    mods.push(name);
                }
            }
            mods.sort();
        }

        let mut prefab_counts = BTreeMap::new();
        let mut entity_total = 0usize;
        if let Some(entities) = &sections.entities {
            for (name, raw) in entities {
                let group = dst_worldgen::inspect_entity_group(raw, false, 0)
                    .with_context(|| format!("inspect ents.{name}"))?;
                entity_total += group.count;
                prefab_counts.insert(name.clone(), group.count);
            }
        }

        Ok(WorldSummary {
            encoding,
            shard: selected.map(|s| s.shard.clone()),
            session,
            snapshot_id: selected.map(|s| s.snapshot_id),
            prefab,
            build_version,
            save_version,
            seed,
            width: dimension(width)?,
            height: dimension(height)?,
            clock,
            season,
            entity_total,
            prefab_counts,
            mods,
            byte_size: bytes.len() as u64,
        })
    })
}

fn extract_clock_and_season(
    sections: &WorldSections<'_>,
) -> (Option<WorldClock>, Option<WorldSeason>) {
    let mut clock = None;
    let mut season = None;
    for group_name in ["world_network", "shard_network"] {
        let Some(raw) = sections.groups.get(group_name) else {
            continue;
        };
        let Ok([Some(persist_raw)]) = extract_table_fields(raw, ["persistdata"]) else {
            continue;
        };
        let Ok([clock_raw, seasons_raw]) = extract_table_fields(persist_raw, ["clock", "seasons"])
        else {
            continue;
        };
        if clock.is_none()
            && let Some(raw) = clock_raw
            && let Ok(Value::Object(obj)) = parse_lua_json(raw)
            && let Some(cycles) = obj.get("cycles").and_then(Value::as_u64)
        {
            clock = Some(WorldClock {
                cycles,
                day: cycles.saturating_add(1),
                phase: obj.get("phase").and_then(Value::as_str).map(str::to_owned),
                remaining_in_phase: obj.get("remainingtimeinphase").and_then(Value::as_f64),
                total_in_phase: obj.get("totaltimeinphase").and_then(Value::as_f64),
                moon_phase_cycle: obj
                    .get("mooomphasecycle")
                    .or_else(|| obj.get("moonphasecycle"))
                    .and_then(Value::as_u64),
            });
        }
        if season.is_none()
            && let Some(raw) = seasons_raw
            && let Ok(Value::Object(obj)) = parse_lua_json(raw)
        {
            season = Some(WorldSeason {
                season: obj.get("season").and_then(Value::as_str).map(str::to_owned),
                elapsed_days: obj.get("elapseddaysinseason").and_then(Value::as_u64),
                remaining_days: obj.get("remainingdaysinseason").and_then(Value::as_u64),
                total_days: obj.get("totaldaysinseason").and_then(Value::as_u64),
                mode: obj.get("mode").and_then(Value::as_str).map(str::to_owned),
            });
        }
    }
    (clock, season)
}

pub(super) fn parse_world_entities_inner(
    bytes: &[u8],
    selected: Option<&SnapshotRef>,
    filter: &EntityFilter,
) -> Result<Option<EntityQueryResult>> {
    snapshot::parse_complete(bytes, |payload, _| {
        let (sections, _) = world_sections(payload, selected)?;
        let limit = filter.limit.unwrap_or(usize::MAX);
        let mut total_matched = 0usize;
        let mut counts_by_prefab = BTreeMap::new();
        let mut entities = Vec::new();

        for (prefab, raw) in sections.entities.iter().flatten() {
            if !filter.prefabs.is_empty() && !filter.prefabs.contains(prefab) {
                continue;
            }
            if let Some(prefix) = &filter.prefix
                && !prefab.starts_with(prefix.as_str())
            {
                continue;
            }
            let remaining = limit.saturating_sub(entities.len());
            let group = dst_worldgen::inspect_entity_group(raw, filter.include_data, remaining)
                .with_context(|| format!("inspect ents.{prefab}"))?;
            if group.count == 0 {
                continue;
            }
            total_matched += group.count;
            counts_by_prefab.insert(prefab.clone(), group.count);
            for rec in group.records {
                entities.push(SavedEntity {
                    prefab: prefab.clone(),
                    id: rec.id,
                    x: rec.x,
                    y: rec.y,
                    z: rec.z,
                    data: rec.data,
                });
            }
        }

        Ok(EntityQueryResult {
            total_matched,
            truncated: entities.len() < total_matched,
            counts_by_prefab,
            entities,
        })
    })
}

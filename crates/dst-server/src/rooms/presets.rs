//! Bundled gameplay templates, room presets, and fleet definitions.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, OnceLock},
};

use anyhow::{Context, Result};
use chrono::Timelike;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Room, validate_number};
use crate::{
    deployment::{DeploymentOptions, PortMapping},
    policy::{DailyWindow, Policy},
    settings::{ClusterConfig, RoomPreset},
};

const BETA_ROOM: u16 = 100;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Presets {
    deployment: DeploymentOptions,
    schedules: Vec<FleetSchedule>,
    parts: BTreeMap<String, RoomPreset>,
    shared: BTreeMap<String, RoomPreset>,
    templates: Vec<Template>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FleetSchedule {
    label: String,
    window: DailyWindow,
    rooms: Vec<[u16; 2]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Template {
    name: String,
    label: String,
    rooms: Vec<[u16; 2]>,
    #[serde(default)]
    parts: Vec<String>,
    #[serde(rename = "preset")]
    changes: RoomPreset,
    #[serde(skip)]
    composed: OnceLock<RoomPreset>,
}

impl Template {
    fn preset(&self) -> &RoomPreset {
        self.composed.get_or_init(|| {
            let mut parts = vec![PRESETS.shared["common"].clone()];
            for name in &self.parts {
                parts.push(
                    PRESETS
                        .parts
                        .get(name)
                        .or_else(|| PRESETS.shared.get(name))
                        .expect("known template part")
                        .clone(),
                );
            }
            parts.push(self.changes.clone());
            RoomPreset::compose(&parts).expect("valid bundled template")
        })
    }
}

static PRESETS: LazyLock<Presets> = LazyLock::new(|| {
    let mut presets: Presets =
        serde_json::from_str(include_str!("../../resources/settings/presets.json"))
            .expect("valid bundled room presets");
    for schedule in &presets.schedules {
        schedule.window.validate().expect("valid fleet window");
        assert!(
            schedule.window.start.minute() == 0 && schedule.window.end.minute() == 0,
            "fleet opening hours must be whole hours"
        );
    }
    for (name, first, second) in [
        ("FOREST_CAVES", "FOREST", "CAVES"),
        ("ENDLESS", "ENDLESS_SETTINGS", "ENDLESS_GENERATION"),
    ] {
        let parts = [presets.parts[first].clone(), presets.parts[second].clone()];
        presets.parts.insert(
            name.into(),
            RoomPreset::compose(&parts).expect("valid bundled preset"),
        );
    }
    presets
});

pub fn template_names() -> Vec<&'static str> {
    PRESETS
        .templates
        .iter()
        .map(|template| template.name.as_str())
        .collect()
}

pub fn preset_names() -> Vec<&'static str> {
    PRESETS.parts.keys().map(String::as_str).collect()
}

pub fn preset(name: &str) -> Result<RoomPreset> {
    PRESETS
        .parts
        .get(name)
        .cloned()
        .context("unknown room preset")
}

fn cluster_name(number: u16, label: &str) -> String {
    format!("LST-朗诵团-{number:03}-{label}")
}

pub fn build_template(
    name: &str,
    number: u16,
    token: &str,
    cluster_key: Option<&str>,
    settings: Option<Map<String, Value>>,
) -> Result<ClusterConfig> {
    validate_number(number)?;
    let template = PRESETS
        .templates
        .iter()
        .find(|template| template.name == name)
        .context("unknown gameplay template")?;
    let mut values = settings.unwrap_or_default();
    values
        .entry("cluster_name")
        .or_insert_with(|| json!(cluster_name(number, &template.label)));
    template.preset().build(token, cluster_key, Some(values))
}

fn contains_room(ranges: &[[u16; 2]], number: u16) -> bool {
    ranges
        .iter()
        .any(|&[start, end]| (start..=end).contains(&number))
}

fn fleet_template(number: u16) -> Result<&'static Template> {
    PRESETS
        .templates
        .iter()
        .find(|template| contains_room(&template.rooms, number))
        .context("LST room number must be in 000-100 or 200-219")
}

pub fn room_numbers() -> Vec<u16> {
    let mut numbers = PRESETS
        .templates
        .iter()
        .flat_map(|template| template.rooms.iter().flat_map(|&[start, end]| start..=end))
        .collect::<Vec<_>>();
    numbers.sort_unstable();
    numbers
}

pub fn room(number: u16) -> Result<(&'static str, &'static str, u8)> {
    let template = fleet_template(number)?;
    let capacity = template
        .preset()
        .data()
        .settings
        .as_ref()
        .expect("fleet template has shared settings")
        .max_players()
        .try_into()?;
    Ok((&template.name, &template.label, capacity))
}

fn fleet_schedule(number: u16) -> Option<&'static FleetSchedule> {
    PRESETS
        .schedules
        .iter()
        .find(|schedule| contains_room(&schedule.rooms, number))
}

pub fn room_name(number: u16) -> Result<String> {
    let template = fleet_template(number)?;
    let label = if number == BETA_ROOM {
        "测试尝鲜"
    } else {
        &template.label
    };
    let name = cluster_name(number, label);
    let Some(schedule) = fleet_schedule(number) else {
        return Ok(name);
    };
    let start = schedule.window.start.hour();
    let end = schedule.window.end.hour();
    Ok(format!(
        "{name}-{} | 每日 {start}-{} 开放",
        schedule.label,
        if end == 0 { 24 } else { end }
    ))
}

pub fn room_schedule(number: u16) -> Result<Option<(&'static str, u8, u8)>> {
    fleet_template(number)?;
    Ok(fleet_schedule(number).map(|schedule| {
        (
            schedule.label.as_str(),
            schedule.window.start.hour() as u8,
            schedule.window.end.hour() as u8,
        )
    }))
}

pub fn build(number: u16, token: &str, cluster_key: Option<&str>) -> Result<ClusterConfig> {
    let template = fleet_template(number)?;
    let settings = Map::from_iter([("cluster_name".into(), room_name(number)?.into())]);
    template.preset().build(token, cluster_key, Some(settings))
}

pub fn fleet_room(number: u16, token: &str, cluster_key: Option<&str>) -> Result<Room> {
    let cluster = build(number, token, cluster_key)?;
    let mut deployment = PRESETS.deployment.clone();
    if number == BETA_ROOM {
        deployment.image = crate::deployment::BETA_IMAGE.into();
    }
    for shard in cluster.data().shards.values() {
        let settings = &shard.settings;
        let base = 30000 + number * 10 + if settings.is_master() { 0 } else { 2 };
        for (offset, port) in [
            (0, settings.server_port()),
            (1, settings.master_server_port()),
        ] {
            deployment.ports.push(PortMapping {
                host: base + offset,
                container: port.try_into()?,
            });
        }
    }
    let room = Room {
        number,
        template: Some(fleet_template(number)?.name.clone()),
        cluster,
        deployment,
        policy: Policy {
            idle_regeneration: number <= 100,
            schedule: fleet_schedule(number)
                .map(|schedule| schedule.window.clone())
                .into_iter()
                .collect(),
            ..Policy::default()
        },
    };
    room.validate()?;
    Ok(room)
}

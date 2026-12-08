//! Native presets, reusable gameplay templates and numbered room plans.

mod definition;

use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::{Context, Result};
use chrono::Timelike;

use super::{Room, validate_number};
use crate::{
    deployment::DeploymentOptions,
    policy::{DailyWindow, Policy},
    settings::{ClusterConfig, RoomPreset, types::ClusterSettings},
};

/// A default catalog contains only native presets. Load a JSON definition with
/// [`Catalog::from_value`] to add templates and assign room numbers.
#[derive(Clone)]
pub struct Catalog {
    parts: BTreeMap<String, RoomPreset>,
    name_prefix: String,
    policy: Policy,
    templates: Vec<Template>,
    rooms: BTreeMap<u16, Slot>,
}

#[derive(Clone)]
struct Template {
    name: String,
    label: String,
    preset: RoomPreset,
    capacity: u8,
}

impl Template {
    fn cluster_name(&self, prefix: &str, number: u16, label: &str) -> String {
        self.preset
            .data()
            .settings
            .as_ref()
            .and_then(|settings| settings.cluster_name())
            .unwrap_or_else(|| format!("{prefix}{number:03}-{label}"))
    }
}

#[derive(Clone)]
struct Slot {
    template: usize,
    name: String,
    deployment: DeploymentOptions,
    idle_regeneration: bool,
    schedule: Option<(String, DailyWindow)>,
}

impl Catalog {
    /// The bundled LST catalog used by the module's template and fleet functions.
    pub fn lst() -> &'static Self {
        static LST: LazyLock<Catalog> = LazyLock::new(|| {
            let definition =
                serde_json::from_str(include_str!("../../resources/settings/lst.json"))
                    .expect("valid bundled LST JSON");
            Catalog::from_value(definition).expect("valid bundled LST catalog")
        });
        &LST
    }

    pub fn template_names(&self) -> Vec<&str> {
        self.templates
            .iter()
            .map(|template| template.name.as_str())
            .collect()
    }

    pub fn preset_names(&self) -> Vec<&str> {
        self.parts.keys().map(String::as_str).collect()
    }

    pub fn preset(&self, name: &str) -> Result<RoomPreset> {
        self.parts.get(name).cloned().context("unknown room preset")
    }

    /// Build a template for any valid room number, without applying fleet rules.
    pub fn build_template(
        &self,
        name: &str,
        number: u16,
        token: &str,
        cluster_key: Option<&str>,
        settings: Option<ClusterSettings>,
    ) -> Result<ClusterConfig> {
        validate_number(number)?;
        let template = self
            .templates
            .iter()
            .find(|template| template.name == name)
            .context("unknown gameplay template")?;
        let mut patch = settings.unwrap_or_default();
        patch.cluster_name.get_or_insert_with(|| {
            Some(template.cluster_name(&self.name_prefix, number, &template.label))
        });
        template.preset.build(token, cluster_key, Some(patch))
    }

    fn slot(&self, number: u16) -> Result<&Slot> {
        self.rooms
            .get(&number)
            .context("room number is not assigned in this catalog")
    }

    pub fn room_numbers(&self) -> Vec<u16> {
        self.rooms.keys().copied().collect()
    }

    pub fn room(&self, number: u16) -> Result<(&str, &str, u8)> {
        let template = &self.templates[self.slot(number)?.template];
        Ok((&template.name, &template.label, template.capacity))
    }

    pub fn room_name(&self, number: u16) -> Result<String> {
        Ok(self.slot(number)?.name.clone())
    }

    /// The named window assigned by room number. The complete schedule, including
    /// any catalog-wide windows, is available on the built room's policy.
    pub fn room_schedule(&self, number: u16) -> Result<Option<(&str, &DailyWindow)>> {
        Ok(self
            .slot(number)?
            .schedule
            .as_ref()
            .map(|(label, window)| (label.as_str(), window)))
    }

    pub fn build(
        &self,
        number: u16,
        token: &str,
        cluster_key: Option<&str>,
    ) -> Result<ClusterConfig> {
        let slot = self.slot(number)?;
        let patch = ClusterSettings {
            cluster_name: Some(Some(slot.name.clone())),
            ..Default::default()
        };
        self.templates[slot.template]
            .preset
            .build(token, cluster_key, Some(patch))
    }

    pub fn fleet_room(&self, number: u16, token: &str, cluster_key: Option<&str>) -> Result<Room> {
        let slot = self.slot(number)?;
        let mut policy = self.policy.clone();
        policy.idle_regeneration |= slot.idle_regeneration;
        if let Some((_, window)) = &slot.schedule {
            policy.schedule.push(window.clone());
        }
        let room = Room {
            number,
            template: Some(self.templates[slot.template].name.clone()),
            cluster: self.build(number, token, cluster_key)?,
            deployment: slot.deployment.clone(),
            policy,
        };
        room.validate()?;
        Ok(room)
    }
}

pub fn template_names() -> Vec<&'static str> {
    Catalog::lst().template_names()
}

pub fn preset_names() -> Vec<&'static str> {
    Catalog::native().preset_names()
}

pub fn preset(name: &str) -> Result<RoomPreset> {
    Catalog::native().preset(name)
}

pub fn build_template(
    name: &str,
    number: u16,
    token: &str,
    cluster_key: Option<&str>,
    settings: Option<ClusterSettings>,
) -> Result<ClusterConfig> {
    Catalog::lst().build_template(name, number, token, cluster_key, settings)
}

pub fn room_numbers() -> Vec<u16> {
    Catalog::lst().room_numbers()
}

pub fn room(number: u16) -> Result<(&'static str, &'static str, u8)> {
    Catalog::lst().room(number)
}

pub fn room_name(number: u16) -> Result<String> {
    Catalog::lst().room_name(number)
}

pub fn room_schedule(number: u16) -> Result<Option<(&'static str, u8, u8)>> {
    Ok(Catalog::lst()
        .room_schedule(number)?
        .map(|(label, window)| (label, window.start.hour() as u8, window.end.hour() as u8)))
}

pub fn build(number: u16, token: &str, cluster_key: Option<&str>) -> Result<ClusterConfig> {
    Catalog::lst().build(number, token, cluster_key)
}

pub fn fleet_room(number: u16, token: &str, cluster_key: Option<&str>) -> Result<Room> {
    Catalog::lst().fleet_room(number, token, cluster_key)
}

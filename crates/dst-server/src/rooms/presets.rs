//! Native presets, reusable gameplay templates and numbered room plans.

mod definition;

use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::{Context, Result};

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

/// Omitted credentials inherit when the configuration is applied to an existing room.
#[derive(Default)]
pub struct TemplateOptions<'a> {
    pub number: u16,
    pub token: Option<&'a str>,
    pub cluster_key: Option<&'a str>,
    pub settings: Option<ClusterSettings>,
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
    /// Explicitly opt into the bundled LST templates and fleet assignments.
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

    pub fn preset(&self, name: &str) -> crate::Result<crate::config::RoomPreset> {
        Ok(self
            .parts
            .get(name)
            .context("unknown room preset")?
            .data()
            .clone())
    }

    /// Build a template with the catalog defaults and no credentials.
    pub fn build_template(&self, name: &str) -> crate::Result<crate::ClusterConfig> {
        self.build_template_with(name, TemplateOptions::default())
    }

    /// Build a template for any valid room number, without applying fleet rules.
    pub fn build_template_with(
        &self,
        name: &str,
        options: TemplateOptions<'_>,
    ) -> crate::Result<crate::ClusterConfig> {
        let TemplateOptions {
            number,
            token,
            cluster_key,
            settings,
        } = options;
        Ok(self
            .validated_template(name, number, token, cluster_key, settings)?
            .into())
    }

    pub(crate) fn validated_template(
        &self,
        name: &str,
        number: u16,
        token: Option<&str>,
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

    pub fn room(&self, number: u16) -> crate::Result<(&str, &str, u8)> {
        let template = &self.templates[self.slot(number)?.template];
        Ok((&template.name, &template.label, template.capacity))
    }

    pub fn room_name(&self, number: u16) -> crate::Result<String> {
        Ok(self.slot(number)?.name.clone())
    }

    /// The named window assigned by room number. The complete schedule, including
    /// any catalog-wide windows, is available on the built room's policy.
    pub fn room_schedule(&self, number: u16) -> crate::Result<Option<(&str, &DailyWindow)>> {
        Ok(self
            .slot(number)?
            .schedule
            .as_ref()
            .map(|(label, window)| (label.as_str(), window)))
    }

    pub fn fleet_room(
        &self,
        number: u16,
        token: Option<&str>,
        cluster_key: Option<&str>,
    ) -> crate::Result<Room> {
        let slot = self.slot(number)?;
        let template = &self.templates[slot.template];
        let patch = ClusterSettings {
            cluster_name: Some(Some(slot.name.clone())),
            ..Default::default()
        };
        let mut policy = self.policy.clone();
        policy.idle_regeneration |= slot.idle_regeneration;
        if let Some((_, window)) = &slot.schedule {
            policy.schedule.push(window.clone());
        }
        let room = Room {
            number,
            template: Some(template.name.clone()),
            cluster: template.preset.build(token, cluster_key, Some(patch))?,
            deployment: slot.deployment.clone(),
            policy,
        };
        room.validate()?;
        Ok(room)
    }
}

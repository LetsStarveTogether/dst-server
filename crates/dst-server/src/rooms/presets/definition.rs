//! Compile the JSON catalog once so invalid plans fail before provisioning.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Catalog, Slot, Template};
use crate::{
    deployment::{DeploymentOptions, PortMapping, configured_ports},
    policy::{DailyWindow, Policy},
    rooms::{validate_number, validate_template},
    settings::{ClusterConfig, ClusterSettings, RoomPreset},
};

crate::validation::object! {
    #[derive(Default, Serialize)]
    #[serde(default)]
    struct Definition {
        parts: BTreeMap<String, RoomPreset>,
        shared: BTreeMap<String, RoomPreset>,
        base: Option<RoomPreset>,
        name_prefix: String,
        templates: Vec<TemplateDefinition>,
        deployment: DeploymentOptions,
        policy: Policy,
        port_plan: Option<PortPlan>,
        idle_regeneration: Vec<[u16; 2]>,
        overrides: Vec<Override>,
        schedules: Vec<Schedule>,
    }
}

crate::validation::object! {
    #[derive(Serialize)]
    struct TemplateDefinition {
        name: String,
        label: Option<String>,
        #[serde(default)]
        rooms: Vec<[u16; 2]>,
        #[serde(default)]
        parts: Vec<String>,
        preset: Option<RoomPreset>,
    }
}

crate::validation::object! {
    #[derive(Serialize)]
    struct Override {
        rooms: Vec<[u16; 2]>,
        label: Option<String>,
        image: Option<String>,
    }
}

crate::validation::object! {
    #[derive(Serialize)]
    struct Schedule {
        rooms: Vec<[u16; 2]>,
        label: String,
        window: DailyWindow,
        #[serde(default)]
        name_suffix: String,
    }
}

crate::validation::object! {
    #[derive(Serialize)]
    struct PortPlan {
        base: u16,
        stride: u16,
    }
}

impl PortPlan {
    fn mappings(&self, number: u16, cluster: &ClusterConfig) -> Result<Vec<PortMapping>> {
        let shards = &cluster.data().shards;
        ensure!(
            shards.len() * 2 <= usize::from(self.stride),
            "port stride is too small for the shards"
        );
        let first = u32::from(self.base) + u32::from(number) * u32::from(self.stride);
        let mut secondary = first + 2;
        let mut ports = Vec::new();
        // Reserve the first pair for the master while retaining shard directory order.
        for shard in shards.values() {
            let settings = &shard.settings;
            let start = if settings.is_master() {
                first
            } else {
                let next = secondary;
                secondary += 2;
                next
            };
            for (host, container) in [
                (start, settings.server_port()),
                (start + 1, settings.master_server_port()),
            ] {
                ports.push(PortMapping {
                    host: host.try_into().context("port plan exceeds 65535")?,
                    container: container.try_into()?,
                });
            }
        }
        Ok(ports)
    }
}

fn assignments<'a, T: Copy>(
    groups: impl IntoIterator<Item = (&'a [[u16; 2]], T)>,
) -> Result<BTreeMap<u16, T>> {
    let mut slots = BTreeMap::new();
    for (ranges, value) in groups {
        for &[start, end] in ranges {
            ensure!(start <= end, "reversed room number range");
            validate_number(end)?;
            for number in start..=end {
                ensure!(
                    slots.insert(number, value).is_none(),
                    "overlapping ranges at room {number:03}"
                );
            }
        }
    }
    Ok(slots)
}

impl Default for Catalog {
    fn default() -> Self {
        Self::native().clone()
    }
}

impl Catalog {
    /// Shared native presets without gameplay templates or room assignments.
    pub fn native() -> &'static Self {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Native {
            parts: BTreeMap<String, RoomPreset>,
            compositions: BTreeMap<String, Vec<String>>,
        }
        static NATIVE: LazyLock<Catalog> = LazyLock::new(|| {
            let Native {
                mut parts,
                compositions,
            } = serde_json::from_str(include_str!("../../../resources/settings/presets.json"))
                .expect("valid bundled native presets");
            for (name, names) in compositions {
                let patches: Vec<_> = names.iter().map(|name| parts[name].clone()).collect();
                let preset = RoomPreset::compose(&patches).expect("valid bundled composition");
                assert!(parts.insert(name, preset).is_none());
            }
            Catalog {
                parts,
                name_prefix: String::new(),
                policy: Policy::default(),
                templates: Vec::new(),
                rooms: BTreeMap::new(),
            }
        });
        &NATIVE
    }

    /// Extend the native presets with a JSON definition.
    /// Templates compose the optional base, named parts in order, then the inline preset.
    /// Each room range is inclusive and may be assigned only once per rule type.
    pub fn from_value(value: Value) -> crate::Result<Self> {
        let input: Definition =
            serde_path_to_error::deserialize(value).map_err(anyhow::Error::from)?;
        Ok(input.compile()?)
    }
}

impl Definition {
    fn compile(self) -> Result<Catalog> {
        self.deployment.validate()?;
        if let Some(plan) = &self.port_plan {
            ensure!(
                self.deployment.ports.is_empty(),
                "port_plan conflicts with deployment.ports"
            );
            ensure!(
                plan.base >= 1024 && plan.stride >= 2,
                "invalid port plan base or stride"
            );
        }
        self.policy.validate()?;
        ensure!(
            self.policy.schedule.is_empty() || self.schedules.is_empty(),
            "schedules conflict with policy.schedule"
        );
        ensure!(
            !self.policy.idle_regeneration || self.idle_regeneration.is_empty(),
            "idle_regeneration conflicts with policy.idle_regeneration"
        );
        for schedule in &self.schedules {
            schedule.window.validate()?;
        }
        let mut catalog = Catalog {
            name_prefix: self.name_prefix,
            policy: self.policy,
            ..Catalog::default()
        };
        let mut names: BTreeSet<_> = catalog.parts.keys().collect();
        for name in self.parts.keys().chain(self.shared.keys()) {
            ensure!(!name.trim().is_empty(), "empty preset name");
            ensure!(names.insert(name), "duplicate preset name {name}");
        }
        catalog.parts.extend(self.parts);
        let mut schedules = assignments(self.schedules.iter().map(|s| (s.rooms.as_slice(), s)))?;
        let mut overrides = assignments(self.overrides.iter().map(|o| (o.rooms.as_slice(), o)))?;
        let mut idle = assignments([(self.idle_regeneration.as_slice(), ())])?;
        let mut used_ports = BTreeSet::new();
        for source in self.templates {
            validate_template(Some(&source.name))?;
            ensure!(!source.name.trim().is_empty(), "empty template name");
            ensure!(
                !catalog.templates.iter().any(|t| t.name == source.name),
                "duplicate template name {}",
                source.name
            );
            let mut parts: Vec<_> = self.base.iter().cloned().collect();
            for name in source.parts {
                parts.push(
                    catalog
                        .parts
                        .get(&name)
                        .or_else(|| self.shared.get(&name))
                        .with_context(|| {
                            format!("unknown preset {name} in template {}", source.name)
                        })?
                        .clone(),
                );
            }
            parts.extend(source.preset);
            let preset = RoomPreset::compose(&parts)?;
            let cluster = preset
                .build(None, None, None)
                .with_context(|| format!("invalid template {}", source.name))?;
            let template = Template {
                label: source.label.unwrap_or_else(|| source.name.clone()),
                name: source.name,
                preset,
                capacity: cluster.data().settings().max_players().try_into()?,
            };
            for number in assignments([(source.rooms.as_slice(), ())])?.into_keys() {
                let change = overrides.remove(&number);
                let schedule = schedules.remove(&number);
                let label = change
                    .and_then(|item| item.label.as_deref())
                    .unwrap_or(&template.label);
                let mut name = template.cluster_name(&catalog.name_prefix, number, label);
                if let Some(schedule) = schedule {
                    name.push_str(&schedule.name_suffix);
                }
                ClusterSettings::from_value(json!({"cluster_name":name}))?;
                let mut deployment = self.deployment.clone();
                if let Some(image) = change.and_then(|item| item.image.as_ref()) {
                    deployment.image.clone_from(image);
                }
                if let Some(plan) = &self.port_plan {
                    deployment.ports = plan.mappings(number, &cluster)?;
                } else if !deployment.ports.is_empty() {
                    let ports = configured_ports(&cluster)?;
                    ensure!(
                        deployment
                            .ports
                            .iter()
                            .all(|p| ports.values().any(|pair| pair.contains(&p.container))),
                        "deployment.ports must refer to shard game or query ports"
                    );
                }
                deployment.validate()?;
                for mapping in &deployment.ports {
                    ensure!(
                        used_ports.insert(mapping.host),
                        "duplicate host port {}",
                        mapping.host
                    );
                }
                let slot = Slot {
                    name,
                    template: catalog.templates.len(),
                    deployment,
                    idle_regeneration: idle.remove(&number).is_some(),
                    schedule: schedule.map(|s| (s.label.clone(), s.window.clone())),
                };
                ensure!(
                    catalog.rooms.insert(number, slot).is_none(),
                    "duplicate assignment for room {number:03}"
                );
            }
            catalog.templates.push(template);
        }
        ensure!(
            schedules.is_empty() && overrides.is_empty() && idle.is_empty(),
            "rule references an unassigned room"
        );
        Ok(catalog)
    }
}

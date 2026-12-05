//! Numbered native rooms, gameplay templates and validated configuration edits.

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{LazyLock, OnceLock},
};

use anyhow::{Context, Result, bail, ensure};
use chrono::Timelike;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::{
    deployment::{ContainerUnit, DeploymentOptions, PortMapping, configured_ports},
    files::{self, PermissionFiles, RoomLock, RoomReader},
    policy::{DailyWindow, Policy},
    settings::{self, ClusterConfig, RoomPreset, types::Resolve},
};

pub const MAX_ROOM_SLOT: u16 = 299;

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
        serde_json::from_str(include_str!("../resources/settings/presets.json"))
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

#[derive(Clone)]
pub struct Room {
    pub number: u16,
    pub template: Option<String>,
    pub cluster: ClusterConfig,
    pub deployment: DeploymentOptions,
    pub policy: Policy,
}

pub(crate) fn without_permissions(mut cluster: Value) -> Value {
    if let Some(fields) = cluster.as_object_mut() {
        for field in settings::PERMISSION_FIELDS {
            fields.remove(field);
        }
    }
    cluster
}

impl Serialize for Room {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        settings::redact(self.as_value()).serialize(serializer)
    }
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Room({})", settings::redact(self.as_value()))
    }
}

impl<'de> Deserialize<'de> for Room {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Self::from_value(Value::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl Room {
    pub(crate) fn read(
        number: u16,
        reader: &RoomReader,
        deployment: DeploymentOptions,
    ) -> Result<Self> {
        let state = reader.read_state()?;
        let room = Self {
            number,
            template: saved_template(&state)?,
            cluster: ClusterConfig::load(reader)?,
            deployment,
            policy: Policy::from_document(&state)?,
        };
        room.validate()?;
        Ok(room)
    }

    pub fn new(number: u16, cluster: ClusterConfig) -> Result<Self> {
        let room = Self {
            number,
            template: None,
            cluster,
            deployment: DeploymentOptions::default(),
            policy: Policy::default(),
        };
        room.validate()?;
        Ok(room)
    }

    pub fn from_value(value: Value) -> Result<Self> {
        let Value::Object(mut value) = value else {
            bail!("room must be an object");
        };
        ensure!(
            value.keys().all(|key| matches!(
                key.as_str(),
                "number" | "template" | "cluster" | "deployment" | "policy"
            )),
            "unknown room field"
        );
        let room = Self {
            number: serde_json::from_value(
                value.remove("number").context("room number is required")?,
            )?,
            template: serde_json::from_value(value.remove("template").unwrap_or(Value::Null))?,
            cluster: ClusterConfig::from_value(
                value
                    .remove("cluster")
                    .context("room cluster is required")?,
            )?,
            deployment: serde_json::from_value(
                value.remove("deployment").unwrap_or_else(|| json!({})),
            )?,
            policy: serde_json::from_value(value.remove("policy").unwrap_or_else(|| json!({})))?,
        };
        room.validate()?;
        Ok(room)
    }

    pub fn validate(&self) -> Result<()> {
        validate_number(self.number)?;
        validate_template(self.template.as_deref())?;
        self.deployment.validate()?;
        self.policy.validate()?;
        Ok(())
    }

    /// The editable representation retains sparse native fields and secret values.
    pub fn as_value(&self) -> Value {
        json!({
            "number": self.number,
            "template": self.template,
            "cluster": without_permissions(self.cluster.as_value()),
            "deployment": self.deployment,
            "policy": self.policy,
        })
    }

    pub fn resolved(&self) -> Value {
        let mut value = self.as_value();
        value["cluster"] = without_permissions(self.cluster.resolved());
        value
    }

    pub fn get(&self, pointer: &str) -> Result<Value> {
        self.validate()?;
        let value = settings::redact(self.resolved());
        let mut current = &value;
        for part in pointer_parts(pointer)? {
            current = pointer_item(current, &part)?;
        }
        Ok(current.clone())
    }

    pub fn edit(&self, pointer: &str, value: Value, unset: bool) -> Result<Self> {
        if unset {
            self.edit_many(&[], &[pointer])
        } else {
            self.edit_many(&[(pointer, value)], &[])
        }
    }

    pub fn edit_many(&self, changes: &[(&str, Value)], unset: &[&str]) -> Result<Self> {
        self.edited(changes, unset)
    }

    pub(crate) fn edited<S: AsRef<str>, U: AsRef<str>>(
        &self,
        changes: &[(S, Value)],
        unset: &[U],
    ) -> Result<Self> {
        self.validate()?;
        let mut edited = Self::from_value(edit_fields(
            self.as_value(),
            self.resolved(),
            changes,
            unset,
        )?)?;
        edited.cluster.copy_permissions_from(&self.cluster);
        Ok(edited)
    }
}

pub(crate) fn edit_fields<S: AsRef<str>, U: AsRef<str>>(
    mut value: Value,
    mut defaults: Value,
    changes: &[(S, Value)],
    unset: &[U],
) -> Result<Value> {
    if let Some(cluster) = defaults.get_mut("cluster").and_then(Value::as_object_mut) {
        // A field edit can supply part of a previously inherited native file.
        cluster
            .entry("mod_settings")
            .or_insert_with(|| settings::types::ModSettings::default().resolved());
        cluster
            .entry("downloads")
            .or_insert_with(|| settings::types::WorkshopDownloads::default().resolved());
    }
    for (pointer, change) in changes {
        edit_pointer(&mut value, &defaults, pointer.as_ref(), change, false)?;
    }
    for pointer in unset {
        edit_pointer(&mut value, &defaults, pointer.as_ref(), &Value::Null, true)?;
    }
    Ok(value)
}

fn validate_number(number: u16) -> Result<()> {
    ensure!(number <= MAX_ROOM_SLOT, "room number must be in 000-299");
    Ok(())
}

fn pointer_parts(pointer: &str) -> Result<Vec<String>> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    ensure!(pointer.starts_with('/'), "invalid JSON Pointer");
    pointer[1..]
        .split('/')
        .map(|part| {
            let mut decoded = String::with_capacity(part.len());
            let mut characters = part.chars();
            while let Some(character) = characters.next() {
                decoded.push(if character == '~' {
                    match characters.next() {
                        Some('0') => '~',
                        Some('1') => '/',
                        _ => bail!("invalid JSON Pointer escape"),
                    }
                } else {
                    character
                });
            }
            Ok(decoded)
        })
        .collect()
}

fn pointer_index(part: &str, length: usize) -> Result<usize> {
    ensure!(
        !part.is_empty()
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && (part == "0" || !part.starts_with('0')),
        "invalid JSON Pointer array index"
    );
    let index = part
        .parse::<usize>()
        .context("invalid JSON Pointer array index")?;
    ensure!(index < length, "JSON Pointer array index is out of range");
    Ok(index)
}

fn pointer_item<'a>(value: &'a Value, part: &str) -> Result<&'a Value> {
    match value {
        Value::Object(object) => object.get(part).context("JSON Pointer field is absent"),
        Value::Array(array) => Ok(&array[pointer_index(part, array.len())?]),
        _ => bail!("JSON Pointer cannot traverse a scalar"),
    }
}

fn pointer_item_mut<'a>(value: &'a mut Value, part: &str) -> Result<&'a mut Value> {
    match value {
        Value::Object(object) => object.get_mut(part).context("JSON Pointer field is absent"),
        Value::Array(array) => {
            let index = pointer_index(part, array.len())?;
            Ok(&mut array[index])
        }
        _ => bail!("JSON Pointer cannot traverse a scalar"),
    }
}

fn edit_pointer(
    data: &mut Value,
    defaults: &Value,
    pointer: &str,
    value: &Value,
    unset: bool,
) -> Result<()> {
    let parts = pointer_parts(pointer)?;
    ensure!(
        !parts.is_empty() && parts[0] != "number",
        "room identity cannot be changed through a configuration field"
    );
    if parts[0] == "cluster" {
        let permission = if let Some(field) = parts.get(1) {
            settings::PERMISSION_FIELDS.contains(&field.as_str())
        } else {
            value.as_object().is_some_and(|fields| {
                settings::PERMISSION_FIELDS
                    .iter()
                    .any(|field| fields.contains_key(*field))
            })
        };
        ensure!(
            !permission,
            "permission lists are managed through player commands"
        );
    }
    let mut target = data;
    let mut fallback = Some(defaults);
    for part in &parts[..parts.len() - 1] {
        fallback = fallback.and_then(|parent| pointer_item(parent, part).ok());
        if let Value::Object(object) = target
            && !object.contains_key(part)
        {
            match fallback {
                Some(Value::Object(_)) => {
                    object.insert(part.clone(), json!({}));
                }
                Some(Value::Array(array)) => {
                    object.insert(part.clone(), Value::Array(array.clone()));
                }
                _ => {}
            }
        }
        target = pointer_item_mut(target, part)?;
    }
    let key = parts.last().expect("nonempty pointer");
    match target {
        Value::Object(object) => {
            if unset {
                ensure!(object.remove(key).is_some(), "JSON Pointer field is absent");
            } else {
                object.insert(key.clone(), value.clone());
            }
        }
        Value::Array(array) if key == "-" && !unset => array.push(value.clone()),
        Value::Array(array) => {
            let index = pointer_index(key, array.len())?;
            if unset {
                array.remove(index);
            } else {
                array[index] = value.clone();
            }
        }
        _ => bail!("JSON Pointer parent is not an object or array"),
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct RoomStore {
    root: PathBuf,
    quadlet_dir: Option<PathBuf>,
}

fn validate_template(template: Option<&str>) -> Result<()> {
    ensure!(
        template.is_none_or(|label| label.len() <= 256),
        "room template label exceeds 256 UTF-8 bytes"
    );
    Ok(())
}

pub(crate) fn saved_template(state: &serde_json::Map<String, Value>) -> Result<Option<String>> {
    let invalid = || settings::NativeFileIssue::new(files::STATE_FILE, "invalid template");
    let template: Option<String> =
        serde_json::from_value(state.get("template").cloned().unwrap_or(Value::Null))
            .with_context(invalid)?;
    validate_template(template.as_deref()).with_context(invalid)?;
    Ok(template)
}

impl RoomStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            quadlet_dir: None,
        }
    }

    pub fn with_quadlet_dir(mut self, directory: impl Into<PathBuf>) -> Self {
        self.quadlet_dir = Some(directory.into());
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self, number: u16) -> Result<PathBuf> {
        validate_number(number)?;
        Ok(self.root.join(format!("{number:03}")))
    }

    pub fn numbers(&self) -> Result<Vec<u16>> {
        match fs::symlink_metadata(&self.root) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            state => {
                state?;
            }
        }
        let root = RoomReader::open(&self.root)?;
        let mut numbers = Vec::new();
        for (name, kind) in root.list_directory("")? {
            if !kind.is_dir() || name.len() != 3 || !name.bytes().all(|byte| byte.is_ascii_digit())
            {
                continue;
            }
            let number: u16 = name.parse()?;
            if number <= MAX_ROOM_SLOT && root.has_file(&Path::new(&name).join("cluster.ini"))? {
                numbers.push(number);
            }
        }
        Ok(numbers)
    }

    pub(crate) fn template(&self, number: u16) -> Result<Option<String>> {
        let state = RoomReader::open(self.path(number)?)?.read_state()?;
        saved_template(&state)
    }

    pub fn load(&self, number: u16) -> Result<Room> {
        let reader = RoomReader::open(self.path(number)?)?;
        self.load_from(number, &reader)
    }

    pub(crate) fn load_from(&self, number: u16, reader: &RoomReader) -> Result<Room> {
        let unit = self.deployment(number, reader.directory())?;
        let deployment = unit
            .as_ref()
            .map(|unit| unit.options.clone())
            .unwrap_or_default();
        let room = Room::read(number, reader, deployment)?;
        if let Some(unit) = unit {
            unit.check_ports(configured_ports(&room.cluster)?)?;
        }
        Ok(room)
    }

    pub(crate) fn deployment(&self, number: u16, room: &Path) -> Result<Option<ContainerUnit>> {
        let Some(directory) = &self.quadlet_dir else {
            return Ok(None);
        };
        let path = directory.join(format!("dst-{number:03}.container"));
        match fs::symlink_metadata(&path) {
            Ok(_) => Ok(Some(ContainerUnit::load_for_room(path, room)?)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn list(&self) -> Result<Vec<Room>> {
        self.numbers()?
            .into_iter()
            .map(|number| self.load(number))
            .collect()
    }

    pub fn save(&self, room: &Room) -> Result<Vec<PathBuf>> {
        room.validate()?;
        let directory = self.path(room.number)?;
        files::create_directory(&directory)?;
        let mut guard = RoomLock::try_acquire(&directory)?;
        if let Some(unit) = self.deployment(room.number, &directory)? {
            ensure!(
                room.deployment == unit.options,
                "use Host.edit to change a managed deployment"
            );
            unit.check_ports(configured_ports(&room.cluster)?)?;
        } else {
            ensure!(
                room.deployment == DeploymentOptions::default(),
                "use Host.create or Host.edit to save deployment options"
            );
        }
        guard.read_state()?;
        let changed = {
            let mut stopped = guard.while_stopped();
            room.cluster.save(&mut stopped, PermissionFiles::Preserve)?
        };
        save_definition_fields(&mut guard, room)?;
        Ok(changed
            .into_iter()
            .map(|path| directory.join(path))
            .collect())
    }

    pub fn save_policy(&self, room: &Room) -> Result<()> {
        let mut guard = RoomLock::try_acquire(self.path(room.number)?)?;
        room.policy.save(&mut guard)
    }
}

pub(crate) fn save_definition_fields(guard: &mut RoomLock, room: &Room) -> Result<()> {
    guard.update_state(|control| {
        control.insert("template".into(), serde_json::to_value(&room.template)?);
        control.insert("policy".into(), serde_json::to_value(&room.policy)?);
        Ok(())
    })
}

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

const BETA_ROOM: u16 = 100;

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

#[cfg(test)]
mod tests;

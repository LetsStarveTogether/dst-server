//! Numbered native rooms, gameplay templates and validated configuration edits.

mod pointer;
mod presets;
#[cfg(test)]
mod tests;

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::{
    deployment::{ContainerUnit, DeploymentOptions, configured_ports},
    files::{self, PermissionFiles, RoomLock, RoomReader},
    policy::Policy,
    settings::{self, ClusterConfig},
};

pub(crate) use pointer::{edit_fields, pointer_within};
pub use presets::{
    build, build_template, fleet_room, preset, preset_names, room, room_name, room_numbers,
    room_schedule, template_names,
};

pub const MAX_ROOM_SLOT: u16 = 299;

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
        Ok(pointer::get_pointer(&value, pointer)?.clone())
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

fn validate_number(number: u16) -> Result<()> {
    ensure!(number <= MAX_ROOM_SLOT, "room number must be in 000-299");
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

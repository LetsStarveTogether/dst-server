//! Numbered native rooms, gameplay templates and validated configuration edits.

mod info;
mod pointer;
mod presets;
#[cfg(test)]
mod tests;

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::{
    deployment::{ContainerUnit, DeploymentOptions, configured_ports},
    files::{self, PermissionFiles, RoomLock, RoomReader},
    policy::Policy,
    settings::{self, ClusterConfig},
};

pub use crate::management::{RoomId, RoomSpec};
pub use info::{RoomInfo, ShardInfo};
pub(crate) use pointer::{edit_fields, edit_path, online_field, pointer_within};
pub use presets::{Catalog, TemplateOptions};

pub const MAX_ROOM_SLOT: u16 = 299;

pub(crate) fn settings_only(changes: &[(String, Value)], unset: &[String]) -> bool {
    changes
        .iter()
        .map(|(path, _)| path)
        .chain(unset)
        .all(|path| pointer_within(path, "/cluster/settings"))
}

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
        settings::redact(self.to_value()).serialize(serializer)
    }
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Room({})", settings::redact(self.to_value()))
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
        cluster: ClusterConfig,
    ) -> Result<Self> {
        let state = reader.read_state()?;
        let room = Self {
            number,
            template: saved_template(&state)?,
            cluster,
            deployment,
            policy: Policy::from_document(&state)?,
        };
        room.validate()?;
        Ok(room)
    }

    pub fn new(number: u16, cluster: impl Into<crate::ClusterConfig>) -> crate::Result<Self> {
        RoomSpec::from(cluster.into()).into_room(number)
    }

    pub fn from_value(mut value: Value) -> crate::Result<Self> {
        let number = value
            .as_object_mut()
            .and_then(|fields| fields.remove("number"))
            .context("expected a numbered room object")?;
        let number = serde_json::from_value(number).context("invalid room number")?;
        RoomSpec::deserialize(value)
            .map_err(anyhow::Error::from)?
            .into_room(number)
    }

    pub fn validate(&self) -> crate::Result<()> {
        validate_number(self.number)?;
        validate_template(self.template.as_deref())?;
        self.deployment.validate()?;
        Ok(self.policy.validate()?)
    }

    pub(crate) fn validate_creation(&self) -> crate::Result<()> {
        self.validate()?;
        for (name, shard) in &self.cluster.data().shards {
            if let Some(Some(world)) = &shard.world
                && let Some(path) = crate::archive::world_presets(name, world)?.first()
            {
                return Err(crate::Error::new(
                    crate::ErrorCode::Unsupported,
                    format!(
                        "creating a room from configuration cannot install {}",
                        path.display()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// The editable representation retains sparse native fields and secret values.
    pub fn to_value(&self) -> Value {
        self.with_cluster(self.cluster.to_value())
    }

    pub fn resolved(&self) -> Value {
        self.with_cluster(self.cluster.resolved())
    }

    fn with_cluster(&self, cluster: Value) -> Value {
        let mut value = json!({
            "number": self.number,
            "template": self.template,
            "deployment": self.deployment.to_value(),
            "policy": self.policy,
        });
        value["cluster"] = without_permissions(cluster);
        value
    }

    pub fn get(&self, pointer: &str) -> crate::Result<Value> {
        self.validate()?;
        let pointer = pointer::parse(pointer)?;
        settings::redact(self.resolved())
            .pointer(pointer.as_str())
            .cloned()
            .ok_or_else(|| crate::Error::invalid("pointer", "JSON Pointer field is absent"))
    }

    /// Return a copy with an explicit value, including JSON null.
    pub fn with_field(&self, pointer: &str, value: Value) -> crate::Result<Self> {
        self.edit_fields(&[(pointer, value)], &[])
    }

    /// Remove the field from a copy so its inherited value can take effect.
    pub fn without_field(&self, pointer: &str) -> crate::Result<Self> {
        self.edit_fields(&[], &[pointer])
    }

    pub fn edit_fields<S: AsRef<str>>(
        &self,
        changes: &[(S, Value)],
        unset: &[S],
    ) -> crate::Result<Self> {
        self.validate()?;
        let mut edited = Self::from_value(edit_fields(
            self.to_value(),
            self.resolved(),
            changes,
            unset,
        )?)?;
        edited.cluster.copy_permissions_from(&self.cluster);
        Ok(edited)
    }
}

pub(crate) struct RoomEdit {
    pub cluster: Option<ClusterConfig>,
    pub replace: bool,
    pub policy: Policy,
    pub policy_changed: bool,
    pub template: Option<String>,
    pub deployment: DeploymentOptions,
}

impl RoomEdit {
    pub fn read(
        reader: &RoomReader,
        deployment: Option<&DeploymentOptions>,
        changes: &[(String, Value)],
        unset: &[String],
    ) -> crate::Result<Self> {
        let state = reader.read_state()?;
        let policy = Policy::from_document(&state)?;
        let mut data = json!({"policy": policy});
        if let Some(deployment) = deployment {
            data["template"] = json!(saved_template(&state)?);
            data["deployment"] = deployment.to_value();
        }

        let mut defaults = data.clone();
        let mut paths = changes.iter().map(|(path, _)| path).chain(unset);
        let first_cluster = paths.clone().find(|p| pointer_within(p, "/cluster"));
        let replace = first_cluster.is_some_and(|p| p == "/cluster");
        let needs_cluster =
            first_cluster.is_some() || paths.any(|p| pointer_within(p, "/deployment"));
        if replace {
            use settings::types::Resolve;
            defaults["cluster"] = settings::types::ClusterConfig::default().resolved();
        } else if needs_cluster {
            let current = ClusterConfig::load(reader)?;
            data["cluster"] = without_permissions(current.to_value());
            defaults["cluster"] = current.resolved();
        }

        let mut edited = edit_fields(data, defaults, changes, unset)
            .map_err(|e| crate::Error::invalid("pointer", e.to_string()))?;
        let fields = edited.as_object().unwrap();
        let next = Policy::from_document(fields)
            .map_err(|e| crate::Error::invalid("policy", e.to_string()))?;
        let template = saved_template(fields)?;
        let deployment: DeploymentOptions = files::state_section(fields, "deployment")?;
        deployment.validate()?;
        let cluster = if replace {
            let data = settings::types::ClusterConfig::from_value(edited["cluster"].take())?;
            Some(ClusterConfig::from_inherited(data, reader)?)
        } else if needs_cluster {
            Some(
                ClusterConfig::from_value(edited["cluster"].take())
                    .map_err(|e| crate::Error::invalid("cluster", e.to_string()))?,
            )
        } else {
            None
        };
        Ok(Self {
            cluster,
            replace,
            policy_changed: policy != next,
            policy: next,
            template,
            deployment,
        })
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
    let template: Option<String> = files::state_section(state, "template").with_context(invalid)?;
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

    pub fn path(&self, number: u16) -> crate::Result<PathBuf> {
        validate_number(number)?;
        Ok(self.root.join(format!("{number:03}")))
    }

    pub fn numbers(&self) -> crate::Result<Vec<u16>> {
        match fs::symlink_metadata(&self.root) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            state => {
                state.context("inspect room root")?;
            }
        }
        let root = RoomReader::open(&self.root)?;
        let mut numbers = Vec::new();
        for (name, kind) in root.list_directory("")? {
            if !kind.is_dir() || name.len() != 3 || !name.bytes().all(|byte| byte.is_ascii_digit())
            {
                continue;
            }
            let number: u16 = name.parse().context("invalid room number")?;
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

    pub fn load(&self, number: u16) -> crate::Result<Room> {
        let reader = RoomReader::open(self.path(number)?)?;
        Ok(self.load_from(number, &reader)?)
    }

    pub(crate) fn load_from(&self, number: u16, reader: &RoomReader) -> Result<Room> {
        let cluster = ClusterConfig::load(reader)?;
        let deployment = self.deployment(number, reader.directory(), &cluster)?;
        Room::read(number, reader, deployment, cluster)
    }

    fn deployment(
        &self,
        number: u16,
        room: &Path,
        cluster: &ClusterConfig,
    ) -> Result<DeploymentOptions> {
        let Some(directory) = &self.quadlet_dir else {
            return Ok(DeploymentOptions::default());
        };
        let path = directory.join(format!("dst-{number:03}.container"));
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(DeploymentOptions::default()),
            Err(error) => Err(error.into()),
            Ok(_) => {
                let unit = ContainerUnit::load_for_room(path, room)?;
                unit.check_ports(configured_ports(cluster)?)?;
                Ok(unit.options)
            }
        }
    }

    pub fn list(&self) -> crate::Result<Vec<Room>> {
        self.numbers()?
            .into_iter()
            .map(|number| self.load(number))
            .collect()
    }

    /// Save a room snapshot. Fields removed by an edit must stay absent from the INI.
    pub fn save(&self, room: &Room) -> crate::Result<Vec<PathBuf>> {
        room.validate()?;
        let directory = self.path(room.number)?;
        files::create_directory(&directory)?;
        let mut guard = RoomLock::try_acquire(&directory)?;
        if room.deployment != self.deployment(room.number, &directory, &room.cluster)? {
            return Err(crate::Error::invalid(
                "deployment",
                "use host create or host edit to save deployment options",
            ));
        }
        guard.read_state()?;
        let changed = room
            .cluster
            .save_editable(&mut guard.while_stopped(), PermissionFiles::Preserve)?;
        save_definition_fields(&mut guard, &room.template, &room.policy)?;
        Ok(changed
            .into_iter()
            .map(|path| directory.join(path))
            .collect())
    }

    pub fn save_policy(&self, room: &Room) -> crate::Result<()> {
        let mut guard = RoomLock::try_acquire(self.path(room.number)?)?;
        Ok(room.policy.save(&mut guard)?)
    }
}

pub(crate) fn save_definition_fields(
    guard: &mut RoomLock,
    template: &Option<String>,
    policy: &Policy,
) -> Result<()> {
    guard.update_state(|control| {
        files::put_section(control, "template", serde_json::to_value(template)?);
        policy.write_to(control)
    })
}

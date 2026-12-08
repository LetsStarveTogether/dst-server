//! Python conversion only; validation and native file operations live in the core.

use std::{borrow::Cow, collections::BTreeMap, path::PathBuf};

use dst_server::{
    annotations,
    files::{self, PermissionFiles, RoomLock, RoomReader},
    lua, rooms, scripts, settings as native,
};
use pyo3::{
    exceptions::PyValueError,
    prelude::*,
    types::{PyDict, PySequence},
};
use serde_json::{Map, Value, json};

use crate::{JsonInput, PyJson, anyhow_error as error, bounded_int, from_python};

const WORLD_MODELS: &[(&str, &str)] = &[
    ("world", "WorldOverrides"),
    ("forest", "ForestOverrides"),
    ("cave", "CaveOverrides"),
    ("quagmire", "QuagmireOverrides"),
    ("lavaarena", "LavaArenaOverrides"),
    ("custom", "CustomWorldOverrides"),
    ("loaded_forest", "_LoadedForestOverrides"),
    ("loaded_cave", "_LoadedCaveOverrides"),
];

impl JsonInput<'_> {
    pub(super) fn arguments(method: &str) -> JsonInput<'static> {
        match method {
            "set_policy" => JsonInput::Model("set_policy"),
            "configure" => JsonInput::Model("configure"),
            "edit_configuration" => JsonInput::Model("edit_configuration"),
            _ => JsonInput::Plain,
        }
    }

    pub(super) fn payload(self, fields: &Map<String, Value>) -> JsonInput<'static> {
        if matches!(self, Self::Model("Request")) {
            return Self::arguments(
                fields
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            );
        }
        let kind = fields.get("kind").and_then(Value::as_str);
        WORLD_MODELS
            .iter()
            .find(|(tag, _)| Some(*tag) == kind)
            .map_or(JsonInput::Plain, |(_, model)| JsonInput::Model(model))
    }

    // Keep model identity until each field has a known destination, including sparse edits.
    pub(super) fn field(self, key: &str) -> JsonInput<'static> {
        use JsonInput::{Changes, IntegerKeys, List, Map, Model, Plain, Unset};
        let parent = match self {
            IntegerKeys => return IntegerKeys,
            Map(model) => return Model(model),
            Model(parent) => parent,
            _ => return Plain,
        };
        match (parent, key) {
            ("HostOperation", "request") => Model("Request"),
            ("HostOperation" | "edit_configuration", "changes") => Changes,
            ("HostOperation" | "edit_configuration", "unset") => Unset,
            ("Room" | "Catalog" | "HostOperation" | "set_policy", "policy") => Model("Policy"),
            ("Room" | "Catalog", "deployment") => Model("DeploymentOptions"),
            ("Room", "cluster") | ("configure" | "ExportOptions", "configuration") => {
                Model("ClusterConfig")
            }
            ("Policy", "schedule") => List("DailyWindow"),
            ("Catalog", "base") | ("Template", "preset") => Model("RoomPreset"),
            ("Catalog", "parts" | "shared") => Map("RoomPreset"),
            ("Catalog", "templates") => List("Template"),
            ("Catalog", "schedules") => List("Schedule"),
            ("Schedule", "window") => Model("DailyWindow"),
            ("ClusterConfig" | "RoomPreset", "settings") => Model("ClusterSettings"),
            ("ClusterConfig" | "RoomPreset", "shards") => Map("ShardConfig"),
            ("ClusterConfig", "downloads") => Model("WorkshopDownloads"),
            ("ClusterConfig", "mod_settings") => Model("ModSettings"),
            ("ShardConfig", "settings") => Model("ShardSettings"),
            ("ShardConfig", "world") => Model("WorldgenOverride"),
            ("ShardConfig", "level") => Model("LevelDataOverride"),
            ("ShardConfig" | "RoomPreset", "mods") => Model("ModOverrides"),
            ("ModOverrides", "entries") => Map("ModOverride"),
            ("WorldgenOverride" | "LevelDataOverride", "overrides") => Model("WorldValues"),
            _ => Plain,
        }
    }

    pub(super) fn item(self, preceding: &[Value]) -> JsonInput<'static> {
        match (self, preceding) {
            (Self::IntegerKeys, _) => JsonInput::IntegerKeys,
            (Self::List(model), _) => JsonInput::Model(model),
            (Self::Changes, _) => JsonInput::Change,
            (Self::Change, [Value::String(pointer)]) => Self::pointer(pointer),
            _ => JsonInput::Plain,
        }
    }

    fn pointer(pointer: &str) -> JsonInput<'static> {
        // Escaped names only occur at map keys, where the model is independent of the name.
        pointer
            .split('/')
            .skip(1)
            .fold(JsonInput::Model("Room"), |input, key| match input {
                JsonInput::List(model) => JsonInput::Model(model),
                _ => input.field(key),
            })
    }

    pub(super) fn configuration(self, config: &Configuration) -> PyResult<Value> {
        match self {
            Self::Model("WorldValues") => {
                let (kind, _) = WORLD_MODELS
                    .iter()
                    .find(|(_, model)| *model == config.model)
                    .ok_or_else(|| {
                        PyValueError::new_err("overrides requires a world override model")
                    })?;
                Ok(json!({"kind":kind,"values":config.value}))
            }
            Self::Model(model) if config.model == model => Ok(config.value.clone()),
            Self::Model("Policy") => Err(PyValueError::new_err(
                "policy must be a Policy or a mapping",
            )),
            Self::Model(model) => Err(PyValueError::new_err(format!(
                "expected {model}, got {}",
                config.model
            ))),
            _ => Err(PyValueError::new_err(format!(
                "{} is not valid here",
                config.model
            ))),
        }
    }
}

fn settings_patch(
    source: Option<&Bound<'_, PyAny>>,
    cluster_key: Option<&str>,
) -> PyResult<Option<native::types::ClusterSettings>> {
    let Some(source) = source else {
        return Ok(None);
    };
    match JsonInput::Model("ClusterSettings").read(source)? {
        Value::Object(fields) => native::RoomPreset::settings_patch(fields, cluster_key)
            .map(Some)
            .map_err(error),
        _ => Err(PyValueError::new_err(
            "settings overrides must be a mapping",
        )),
    }
}

fn extend_object(
    target: &mut Value,
    fields: Option<&Bound<'_, PyDict>>,
    model: &str,
    object_error: &str,
) -> PyResult<()> {
    let object = target
        .as_object_mut()
        .ok_or_else(|| PyValueError::new_err(object_error.to_owned()))?;
    if let Some(fields) = fields
        && let Value::Object(entries) = JsonInput::Model(model).read(fields.as_any())?
    {
        object.extend(entries);
    }
    Ok(())
}

fn dump_value(value: Value, secrets: bool) -> PyJson {
    PyJson(if secrets {
        value
    } else {
        native::redact(value)
    })
}

fn check_typed<T>(
    value: &Value,
    message: &str,
    validate: impl FnOnce(&T) -> anyhow::Result<()>,
) -> PyResult<()>
where
    T: serde::de::DeserializeOwned,
{
    let parsed = T::deserialize(value).map_err(|_| PyValueError::new_err(message.to_owned()))?;
    validate(&parsed).map_err(error)
}

fn checked(model: &str, value: Value) -> PyResult<Configuration> {
    match model {
        "Policy" => check_typed::<dst_server::policy::Policy>(
            &value,
            "invalid Policy configuration",
            dst_server::policy::Policy::validate,
        )?,
        "DeploymentOptions" => check_typed::<dst_server::deployment::DeploymentOptions>(
            &value,
            "invalid DeploymentOptions configuration",
            dst_server::deployment::DeploymentOptions::validate,
        )?,
        "DailyWindow" => check_typed::<dst_server::policy::DailyWindow>(
            &value,
            "invalid DailyWindow configuration",
            dst_server::policy::DailyWindow::validate,
        )?,
        "Room" | "RoomDeployment" => {
            return Err(PyValueError::new_err("use Room or DeploymentOptions"));
        }
        _ => native::validate(model, &value).map_err(error)?,
    }
    Ok(Configuration {
        model: model.into(),
        value,
    })
}

fn roundtrip_defaults<T>(value: &Value, message: &str) -> PyResult<Value>
where
    T: serde::de::DeserializeOwned + serde::Serialize,
{
    let parsed = T::deserialize(value).map_err(|_| PyValueError::new_err(message.to_owned()))?;
    Ok(serde_json::to_value(parsed).unwrap())
}

#[derive(Clone)]
#[pyclass(module = "dst_server._native", frozen)]
pub(crate) struct Configuration {
    pub(crate) model: String,
    pub(crate) value: Value,
}

impl Configuration {
    fn from_preset(preset: native::RoomPreset) -> Self {
        Self {
            model: "RoomPreset".into(),
            value: preset.into_value(),
        }
    }

    pub(crate) fn from_cluster(cluster: &native::ClusterConfig) -> Self {
        Self {
            model: "ClusterConfig".into(),
            value: cluster.as_value(),
        }
    }

    fn defaults(&self) -> PyResult<Value> {
        match self.model.as_str() {
            "Policy" => {
                roundtrip_defaults::<dst_server::policy::Policy>(&self.value, "invalid policy")
            }
            "DeploymentOptions" => roundtrip_defaults::<dst_server::deployment::DeploymentOptions>(
                &self.value,
                "invalid deployment",
            ),
            "DailyWindow" => Ok(self.value.clone()),
            model => native::resolved(model, &self.value).map_err(error),
        }
    }
}

#[pymethods]
impl Configuration {
    #[new]
    #[pyo3(signature = (model, values=None, **fields))]
    fn new(
        model: &str,
        values: Option<&Bound<'_, PyAny>>,
        fields: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let mut value = values
            .map(|value| JsonInput::Model(model).read(value))
            .transpose()?
            .unwrap_or_else(|| json!({}));
        extend_object(&mut value, fields, model, "configuration must be an object")?;
        checked(model, value)
    }

    #[getter]
    fn model(&self) -> &str {
        &self.model
    }

    #[pyo3(signature = (*, defaults=false, secrets=false))]
    fn dump(&self, defaults: bool, secrets: bool) -> PyResult<PyJson> {
        let value = if defaults {
            self.defaults()?
        } else {
            self.value.clone()
        };
        Ok(dump_value(value, secrets))
    }

    #[pyo3(signature = (**changes))]
    fn replace(&self, changes: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let mut value = self.value.clone();
        extend_object(
            &mut value,
            changes,
            &self.model,
            "configuration must be an object",
        )?;
        checked(&self.model, value)
    }

    #[staticmethod]
    #[pyo3(signature = (model, source, *, kind=None))]
    fn parse(model: &str, source: &str, kind: Option<&str>) -> PyResult<Self> {
        let result = match model {
            "ClusterSettings" | "ShardSettings" => native::parse_ini(model, source),
            "WorldgenOverride" => native::WorldgenOverride::parse_with_kind(source, kind)
                .map(native::WorldgenOverride::into_value),
            "LevelDataOverride" => native::LevelDataOverride::parse_with_kind(source, kind)
                .map(native::LevelDataOverride::into_value),
            "ModOverrides" => {
                native::ModOverrides::parse(source).map(native::ModOverrides::into_value)
            }
            "ModSettings" => {
                native::ModSettings::parse(source).map(native::ModSettings::into_value)
            }
            "WorkshopDownloads" => {
                native::WorkshopDownloads::parse(source).map(native::WorkshopDownloads::into_value)
            }
            _ => {
                return Err(PyValueError::new_err(
                    "this model has no standalone native file",
                ));
            }
        };
        Ok(Self {
            model: model.into(),
            value: result.map_err(error)?,
        })
    }

    #[staticmethod]
    #[pyo3(signature = (directory, *, world_kinds=None, level_kinds=None))]
    fn load(
        py: Python<'_>,
        directory: PathBuf,
        world_kinds: Option<BTreeMap<String, String>>,
        level_kinds: Option<BTreeMap<String, String>>,
    ) -> PyResult<Self> {
        py.detach(|| {
            let room = RoomReader::open(directory)?;
            native::ClusterConfig::load_with_kinds(
                &room,
                &world_kinds.unwrap_or_default(),
                &level_kinds.unwrap_or_default(),
            )
        })
        .map(|cluster| Self::from_cluster(&cluster))
        .map_err(error)
    }

    #[pyo3(signature = (*, multi_shard=false))]
    fn render(&self, multi_shard: bool) -> PyResult<String> {
        match self.model.as_str() {
            "ClusterSettings" | "ShardSettings" => {
                native::render_ini(&self.model, &self.value, multi_shard)
            }
            "WorldgenOverride" => {
                native::WorldgenOverride::from_ref(&self.value).and_then(|v| v.render())
            }
            "LevelDataOverride" => {
                native::LevelDataOverride::from_ref(&self.value).and_then(|v| v.render())
            }
            "ModOverrides" => native::ModOverrides::from_ref(&self.value).and_then(|v| v.render()),
            "ModSettings" => native::ModSettings::from_ref(&self.value).and_then(|v| v.render()),
            "WorkshopDownloads" => {
                native::WorkshopDownloads::from_ref(&self.value).and_then(|v| v.render())
            }
            _ => {
                return Err(PyValueError::new_err(
                    "use files() for complete cluster configuration",
                ));
            }
        }
        .map_err(error)
    }

    fn files(&self) -> PyResult<PyJson> {
        if self.model != "ClusterConfig" {
            return Err(PyValueError::new_err("files requires ClusterConfig"));
        }
        let files = native::ClusterConfig::from_ref(&self.value)
            .and_then(|cluster| cluster.files())
            .map_err(error)?;
        PyJson::serialize_with(files, "configuration path is not UTF-8")
    }

    #[pyo3(signature = (directory, *, replace_permissions=false))]
    fn save(
        &self,
        py: Python<'_>,
        directory: PathBuf,
        replace_permissions: bool,
    ) -> PyResult<Vec<PathBuf>> {
        if self.model != "ClusterConfig" {
            return Err(PyValueError::new_err(
                "save requires complete ClusterConfig",
            ));
        }
        let cluster = native::ClusterConfig::from_ref(&self.value).map_err(error)?;
        py.detach(|| {
            files::create_directory(&directory)?;
            let mut room = RoomLock::try_acquire(&directory)?;
            let mut stopped = room.while_stopped();
            let changed = cluster.save(
                &mut stopped,
                if replace_permissions {
                    PermissionFiles::ReplaceOffline
                } else {
                    PermissionFiles::Preserve
                },
            )?;
            Ok::<_, anyhow::Error>(
                changed
                    .into_iter()
                    .map(|path| directory.join(path))
                    .collect(),
            )
        })
        .map_err(error)
    }

    #[staticmethod]
    fn compose(parts: Vec<PyRef<'_, Configuration>>) -> PyResult<Self> {
        let parts = parts
            .iter()
            .map(|part| {
                if part.model != "RoomPreset" {
                    return Err(PyValueError::new_err("compose requires RoomPreset values"));
                }
                native::RoomPreset::from_ref(&part.value).map_err(error)
            })
            .collect::<PyResult<Vec<_>>>()?;
        native::RoomPreset::compose(&parts)
            .map(Self::from_preset)
            .map_err(error)
    }

    #[pyo3(signature = (*, token="", cluster_key=None, settings=None))]
    fn build(
        &self,
        token: &str,
        cluster_key: Option<&str>,
        settings: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        if self.model != "RoomPreset" {
            return Err(PyValueError::new_err("build requires a RoomPreset"));
        }
        let settings = settings_patch(settings, cluster_key)?;
        native::RoomPreset::from_ref(&self.value)
            .and_then(|preset| preset.build(token, cluster_key, settings))
            .map(|cluster| Self::from_cluster(&cluster))
            .map_err(error)
    }

    fn __repr__(&self) -> String {
        format!("{}({})", self.model, native::redact(self.value.clone()))
    }
}

#[derive(Clone)]
#[pyclass(module = "dst_server._native", frozen)]
pub(crate) struct Room {
    pub(crate) inner: rooms::Room,
}

#[pymethods]
impl Room {
    #[new]
    #[pyo3(signature = (value=None, **fields))]
    fn new(value: Option<&Bound<'_, PyAny>>, fields: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let mut value = value
            .map(|value| JsonInput::Model("Room").read(value))
            .transpose()?
            .unwrap_or_else(|| json!({}));
        if fields.is_some() {
            extend_object(&mut value, fields, "Room", "room must be an object")?;
        }
        rooms::Room::from_value(value)
            .map(|inner| Self { inner })
            .map_err(error)
    }

    #[getter]
    fn number(&self) -> u16 {
        self.inner.number
    }

    #[getter]
    fn cluster(&self) -> Configuration {
        Configuration::from_cluster(&self.inner.cluster)
    }

    /// Return only public settings and mapped game ports, never connection secrets.
    #[pyo3(signature = (address=None))]
    fn public_info(&self, address: Option<&str>) -> PyResult<PyJson> {
        PyJson::serialize(self.inner.public_info(address).map_err(error)?)
    }

    #[pyo3(signature = (*, defaults=false, secrets=false))]
    fn dump(&self, defaults: bool, secrets: bool) -> PyJson {
        let value = if defaults {
            self.inner.resolved()
        } else {
            self.inner.as_value()
        };
        dump_value(value, secrets)
    }

    #[pyo3(signature = (pointer=""))]
    fn get(&self, pointer: &str) -> PyResult<PyJson> {
        self.inner.get(pointer).map(PyJson).map_err(error)
    }

    #[pyo3(signature = (pointer, value=None, *, unset=false))]
    fn edit(&self, pointer: &str, value: Option<&Bound<'_, PyAny>>, unset: bool) -> PyResult<Self> {
        self.inner
            .edit(
                pointer,
                value
                    .map(|value| JsonInput::pointer(pointer).read(value))
                    .transpose()?
                    .unwrap_or(Value::Null),
                unset,
            )
            .map(|inner| Self { inner })
            .map_err(error)
    }

    #[pyo3(signature = (changes=None, *, unset=None))]
    fn edit_many(
        &self,
        changes: Option<&Bound<'_, PySequence>>,
        unset: Option<Vec<String>>,
    ) -> PyResult<Self> {
        let edits: Vec<(String, Value)> = changes
            .map(|sequence| JsonInput::Changes.deserialize(sequence.as_any()))
            .transpose()?
            .unwrap_or_default();
        self.inner
            .edit_many(&edits, unset.as_deref().unwrap_or_default())
            .map(|inner| Self { inner })
            .map_err(error)
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[derive(Clone)]
#[pyclass(module = "dst_server._native", frozen)]
pub(crate) struct RoomStore {
    pub(crate) inner: rooms::RoomStore,
}

fn number(value: &Bound<'_, PyAny>) -> PyResult<u16> {
    bounded_int(
        value,
        0,
        u64::from(u16::MAX),
        "room number must be an unsigned integer",
    )
}

#[pymethods]
impl RoomStore {
    #[new]
    #[pyo3(signature = (root, *, quadlet_dir=None))]
    fn new(root: PathBuf, quadlet_dir: Option<PathBuf>) -> Self {
        let inner = rooms::RoomStore::new(root);
        Self {
            inner: if let Some(directory) = quadlet_dir {
                inner.with_quadlet_dir(directory)
            } else {
                inner
            },
        }
    }

    #[getter]
    fn root(&self) -> PathBuf {
        self.inner.root().to_owned()
    }

    fn path(&self, #[pyo3(from_py_with = number)] room_number: u16) -> PyResult<PathBuf> {
        self.inner.path(room_number).map_err(error)
    }

    fn numbers(&self, py: Python<'_>) -> PyResult<Vec<u16>> {
        py.detach(|| self.inner.numbers()).map_err(error)
    }

    fn load(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = number)] room_number: u16,
    ) -> PyResult<Room> {
        py.detach(|| self.inner.load(room_number))
            .map(|inner| Room { inner })
            .map_err(error)
    }

    fn list(&self, py: Python<'_>) -> PyResult<Vec<Room>> {
        py.detach(|| self.inner.list())
            .map(|rooms| rooms.into_iter().map(|inner| Room { inner }).collect())
            .map_err(error)
    }

    fn save(&self, py: Python<'_>, room: &Room) -> PyResult<Vec<PathBuf>> {
        py.detach(|| self.inner.save(&room.inner)).map_err(error)
    }

    fn save_policy(&self, py: Python<'_>, room: &Room) -> PyResult<()> {
        py.detach(|| self.inner.save_policy(&room.inner))
            .map_err(error)
    }
}

/// Reusable native preset library with optional custom templates and room assignments.
#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct Catalog {
    inner: Cow<'static, rooms::Catalog>,
}

#[pymethods]
impl Catalog {
    #[new]
    #[pyo3(signature = (value=None))]
    fn new(value: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let inner = match value {
            None => Cow::Borrowed(rooms::Catalog::native()),
            Some(value) => Cow::Owned(
                rooms::Catalog::from_value(JsonInput::Model("Catalog").read(value)?)
                    .map_err(error)?,
            ),
        };
        Ok(Self { inner })
    }

    /// Select the bundled community catalog explicitly.
    #[staticmethod]
    fn lst() -> Self {
        Self {
            inner: Cow::Borrowed(rooms::Catalog::lst()),
        }
    }

    fn template_names(&self) -> Vec<&str> {
        self.inner.template_names()
    }

    fn preset_names(&self) -> Vec<&str> {
        self.inner.preset_names()
    }

    fn preset(&self, name: &str) -> PyResult<Configuration> {
        self.inner
            .preset(name)
            .map(Configuration::from_preset)
            .map_err(error)
    }

    fn room_numbers(&self) -> Vec<u16> {
        self.inner.room_numbers()
    }

    #[pyo3(signature = (name, *, number=None, token="", cluster_key=None, settings=None))]
    fn build_template(
        &self,
        name: &str,
        number: Option<&Bound<'_, PyAny>>,
        token: &str,
        cluster_key: Option<&str>,
        settings: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Configuration> {
        let number = number.map(self::number).transpose()?.unwrap_or(0);
        let settings = settings_patch(settings, cluster_key)?;
        self.inner
            .build_template(name, number, token, cluster_key, settings)
            .map(|cluster| Configuration::from_cluster(&cluster))
            .map_err(error)
    }

    #[pyo3(signature = (room_number, *, token="", cluster_key=None))]
    fn fleet_room(
        &self,
        #[pyo3(from_py_with = number)] room_number: u16,
        token: &str,
        cluster_key: Option<&str>,
    ) -> PyResult<Room> {
        self.inner
            .fleet_room(room_number, token, cluster_key)
            .map(|inner| Room { inner })
            .map_err(error)
    }

    fn room_name(&self, #[pyo3(from_py_with = number)] room_number: u16) -> PyResult<String> {
        self.inner.room_name(room_number).map_err(error)
    }

    fn room_schedule(
        &self,
        #[pyo3(from_py_with = number)] room_number: u16,
    ) -> PyResult<Option<PyJson>> {
        self.inner
            .room_schedule(room_number)
            .map_err(error)?
            .map(|(label, window)| {
                let mut data = PyJson::serialize(window)?;
                data.0["label"] = label.into();
                Ok(data)
            })
            .transpose()
    }
}

#[pyfunction]
pub(super) fn template_names() -> Vec<&'static str> {
    rooms::template_names()
}
#[pyfunction]
pub(super) fn preset_names() -> Vec<&'static str> {
    rooms::preset_names()
}
#[pyfunction]
pub(super) fn preset(name: &str) -> PyResult<Configuration> {
    rooms::preset(name)
        .map(Configuration::from_preset)
        .map_err(error)
}
#[pyfunction]
pub(super) fn room_numbers() -> Vec<u16> {
    rooms::room_numbers()
}
#[pyfunction]
#[pyo3(signature = (name, *, number=None, token="", cluster_key=None, settings=None))]
pub(super) fn build_template(
    name: &str,
    number: Option<&Bound<'_, PyAny>>,
    token: &str,
    cluster_key: Option<&str>,
    settings: Option<&Bound<'_, PyAny>>,
) -> PyResult<Configuration> {
    Catalog::lst().build_template(name, number, token, cluster_key, settings)
}
#[pyfunction]
#[pyo3(signature = (room_number, *, token="", cluster_key=None))]
pub(super) fn fleet_room(
    #[pyo3(from_py_with = number)] room_number: u16,
    token: &str,
    cluster_key: Option<&str>,
) -> PyResult<Room> {
    Catalog::lst().fleet_room(room_number, token, cluster_key)
}
#[pyfunction]
pub(super) fn room_name(#[pyo3(from_py_with = number)] room_number: u16) -> PyResult<String> {
    rooms::room_name(room_number).map_err(error)
}
#[pyfunction]
pub(super) fn room_schedule(
    #[pyo3(from_py_with = number)] room_number: u16,
) -> PyResult<Option<(&'static str, u8, u8)>> {
    rooms::room_schedule(room_number).map_err(error)
}

#[pyfunction]
pub(super) fn build_bundle(py: Python<'_>, source: PathBuf, output: PathBuf) -> PyResult<PyJson> {
    let bundle = py
        .detach(|| scripts::build_bundle(source, output))
        .map_err(error)?;
    PyJson::serialize_with(bundle, "bundle result is not JSON")
}
#[pyfunction]
#[pyo3(signature = (path, *, source=None))]
pub(super) fn verify_bundle(
    py: Python<'_>,
    path: PathBuf,
    source: Option<PathBuf>,
) -> PyResult<PyJson> {
    let bundle = py
        .detach(|| scripts::verify_bundle(path, source.as_deref()))
        .map_err(error)?;
    PyJson::serialize_with(bundle, "bundle result is not JSON")
}
#[pyfunction]
pub(super) fn generate_components(py: Python<'_>, directory: PathBuf) -> PyResult<String> {
    py.detach(|| annotations::generate_components(directory))
        .map_err(error)
}
#[pyfunction]
pub(super) fn generate_modutil(py: Python<'_>, path: PathBuf) -> PyResult<String> {
    py.detach(|| annotations::generate_modutil(path))
        .map_err(error)
}
#[pyfunction]
pub(super) fn parse_component(
    source: &str,
    filename: &str,
    class_name: &str,
    folder_name: &str,
) -> PyResult<(Vec<String>, Vec<String>)> {
    annotations::parse_component(source, filename, class_name, folder_name).map_err(error)
}
#[pyfunction]
pub(super) fn parse_modutil(source: &str, filename: &str) -> PyResult<Vec<String>> {
    annotations::parse_modutil(source, filename).map_err(error)
}
#[pyfunction]
pub(super) fn parse_lua_literal(source: &str) -> PyResult<PyJson> {
    lua::parse_literal(source).map(PyJson).map_err(error)
}
#[pyfunction]
pub(super) fn parse_lua_return_table(source: &str) -> PyResult<PyJson> {
    lua::parse_return_table(source).map(PyJson).map_err(error)
}
#[pyfunction]
pub(super) fn render_lua_literal(value: &Bound<'_, PyAny>) -> PyResult<String> {
    lua::render_literal(&from_python(value)?).map_err(error)
}

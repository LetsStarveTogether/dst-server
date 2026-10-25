//! Python conversion only; validation and native file operations live in the core.

use std::{borrow::Cow, collections::BTreeMap, path::PathBuf};

use dst_server::{
    config, rooms,
    runtime::files::{PermissionFiles, RoomReader},
    runtime::settings as native,
    tools::annotations,
    tools::lua,
    tools::scripts,
};
use pyo3::{
    prelude::*,
    types::{PyDict, PySequence},
};
use serde_json::{Map, Value, json};

use crate::{JsonInput, PyJson, anyhow_error as error, bounded_int, from_python, py_error};

fn invalid(message: impl Into<String>) -> PyErr {
    py_error(dst_server::Error::invalid("configuration", message))
}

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
            ("DeploymentOptions", "ports") => List("PortMapping"),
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
                    .ok_or_else(|| invalid("overrides requires a world override model"))?;
                Ok(json!({"kind":kind,"values":config.value}))
            }
            Self::Model(model) if config.model == model => Ok(config.value.clone()),
            Self::Model("Policy") => Err(invalid("policy must be a Policy or a mapping")),
            Self::Model(model) => Err(invalid(format!("expected {model}, got {}", config.model))),
            _ => Err(invalid(format!("{} is not valid here", config.model))),
        }
    }
}

pub(crate) fn config_files(files: BTreeMap<String, Vec<u8>>) -> PyResult<config::ConfigFiles> {
    let mut source = BTreeMap::new();
    for (name, bytes) in files {
        if source.insert(PathBuf::from(name), bytes).is_some() {
            return Err(invalid("duplicate configuration path"));
        }
    }
    Ok(source)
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
        _ => Err(invalid("settings overrides must be a mapping")),
    }
}

#[pyclass(module = "dst_server._native", frozen)]
pub(crate) struct Configuration {
    model: String,
    value: Value,
}

impl Configuration {
    fn snapshot(model: &str, value: Value) -> Self {
        Self {
            model: model.into(),
            value,
        }
    }

    fn typed<T: serde::de::DeserializeOwned>(&self) -> PyResult<T> {
        T::deserialize(&self.value)
            .map_err(|_| invalid(format!("invalid {} configuration", self.model)))
    }

    fn from_cluster(cluster: &native::ClusterConfig) -> Self {
        let mut value = cluster.as_value();
        // An unset INI still exposes an editable ClusterSettings in Python.
        if cluster.data().settings.is_none() {
            value["settings"] = json!({});
        }
        Self::snapshot("ClusterConfig", value)
    }

    pub(crate) fn from_config(cluster: &config::ClusterConfig) -> Self {
        Self::snapshot("ClusterConfig", cluster.to_value())
    }

    pub(crate) fn cluster(&self) -> PyResult<config::ClusterConfig> {
        if self.model != "ClusterConfig" {
            return Err(invalid("expected ClusterConfig"));
        }
        config::ClusterConfig::from_value(self.value.clone()).map_err(py_error)
    }

    pub(crate) fn into_python(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let model = py
            .import("dst_server.config")?
            .getattr(self.model.as_str())?;
        Ok(model.call_method1("_from_native", (self,))?.unbind())
    }

    fn defaults(&self) -> PyResult<Value> {
        match self.model.as_str() {
            "Policy" => Ok(json!(self.typed::<config::Policy>()?)),
            "DeploymentOptions" => Ok(self.typed::<config::DeploymentOptions>()?.as_value()),
            "DailyWindow" | "PortMapping" => Ok(self.value.clone()),
            model => native::resolved(model, &self.value).map_err(error),
        }
    }
}

#[pymethods]
impl Configuration {
    #[new]
    fn new(model: &str, values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let value = JsonInput::Model(model).read(values)?;
        if model == "ClusterConfig" {
            return config::ClusterConfig::from_value(value)
                .map(|cluster| Self::from_config(&cluster))
                .map_err(py_error);
        }
        let snapshot = Self::snapshot(model, value);
        match model {
            "Policy" => snapshot.typed::<config::Policy>()?.validate(),
            "DeploymentOptions" => snapshot
                .typed::<config::DeploymentOptions>()?
                .validate()
                .map_err(anyhow::Error::from),
            "DailyWindow" => snapshot.typed::<config::DailyWindow>()?.validate(),
            "PortMapping" => snapshot.typed::<config::PortMapping>()?.validate(),
            _ => {
                native::validate_fields(model, &snapshot.value).map_err(py_error)?;
                return Ok(snapshot);
            }
        }
        .map_err(error)?;
        Ok(snapshot)
    }

    fn validate(&self) -> PyResult<()> {
        match self.model.as_str() {
            "Policy" | "DeploymentOptions" | "DailyWindow" | "PortMapping" => Ok(()),
            model => native::validate(model, &self.value).map_err(error),
        }
    }

    #[pyo3(signature = (*, defaults=false, secrets=false))]
    fn dump(&self, defaults: bool, secrets: bool) -> PyResult<PyJson<Cow<'_, Value>>> {
        let mut value = if defaults {
            Cow::Owned(self.defaults()?)
        } else {
            Cow::Borrowed(&self.value)
        };
        if !secrets {
            value = Cow::Owned(native::redact(value.into_owned()));
        }
        Ok(PyJson(value))
    }

    #[staticmethod]
    #[pyo3(signature = (model, source, *, kind=None))]
    fn parse(model: &str, source: &str, kind: Option<&str>) -> PyResult<Self> {
        let value = match model {
            "ClusterConfig" => config::ClusterConfig::parse(source).map(|v| v.to_value()),
            "ClusterSettings" => config::ClusterSettings::parse(source).map(|v| v.to_value()),
            "ShardSettings" => config::ShardSettings::parse(source).map(|v| v.to_value()),
            "WorldgenOverride" => {
                config::WorldgenOverride::parse_with_kind(source, kind).map(|v| v.to_value())
            }
            "LevelDataOverride" => {
                config::LevelDataOverride::parse_with_kind(source, kind).map(|v| v.to_value())
            }
            "ModOverrides" => config::ModOverrides::parse(source).map(|v| v.to_value()),
            "ModSettings" => config::ModSettings::parse(source).map(|v| v.to_value()),
            "WorkshopDownloads" => config::WorkshopDownloads::parse(source).map(|v| v.to_value()),
            _ => return Err(invalid("this model has no standalone native file")),
        }
        .map_err(py_error)?;
        Ok(Self::snapshot(model, value))
    }

    #[staticmethod]
    fn from_file(py: Python<'_>, model: &str, source: PathBuf) -> PyResult<Self> {
        let value = py
            .detach(|| -> dst_server::Result<Value> {
                Ok(match model {
                    "ClusterConfig" => config::ClusterConfig::from_file(source)?.to_value(),
                    "ClusterSettings" => config::ClusterSettings::from_file(source)?.to_value(),
                    "ShardSettings" => config::ShardSettings::from_file(source)?.to_value(),
                    "WorldgenOverride" => config::WorldgenOverride::from_file(source)?.to_value(),
                    "LevelDataOverride" => config::LevelDataOverride::from_file(source)?.to_value(),
                    "ModOverrides" => config::ModOverrides::from_file(source)?.to_value(),
                    "ModSettings" => config::ModSettings::from_file(source)?.to_value(),
                    "WorkshopDownloads" => config::WorkshopDownloads::from_file(source)?.to_value(),
                    _ => {
                        return Err(dst_server::Error::invalid(
                            "model",
                            "this model has no standalone native file",
                        ));
                    }
                })
            })
            .map_err(py_error)?;
        Ok(Self::snapshot(model, value))
    }

    #[staticmethod]
    #[pyo3(signature = (source, *, world_kinds=None, level_kinds=None))]
    fn from_dir(
        py: Python<'_>,
        source: PathBuf,
        world_kinds: Option<BTreeMap<String, String>>,
        level_kinds: Option<BTreeMap<String, String>>,
    ) -> PyResult<Self> {
        py.detach(|| {
            let room = RoomReader::open(source)?;
            native::ClusterConfig::load_with_kinds(
                &room,
                &world_kinds.unwrap_or_default(),
                &level_kinds.unwrap_or_default(),
            )
        })
        .map(|cluster| Self::from_cluster(&cluster))
        .map_err(error)
    }

    #[staticmethod]
    fn from_files(py: Python<'_>, files: BTreeMap<String, Vec<u8>>) -> PyResult<Self> {
        let source = config_files(files)?;
        py.detach(|| config::ClusterConfig::from_files(&source))
            .map(|cluster| Self::from_config(&cluster))
            .map_err(py_error)
    }

    #[pyo3(signature = (*, multi_shard=None))]
    fn render(&self, multi_shard: Option<bool>) -> PyResult<String> {
        if let Some(multi) = multi_shard {
            return native::render_ini(&self.model, &self.value, multi).map_err(error);
        }
        match self.model.as_str() {
            "ClusterConfig" => self.cluster()?.render(),
            "ClusterSettings" => self.typed::<config::ClusterSettings>()?.render(),
            "ShardSettings" => self.typed::<config::ShardSettings>()?.render(),
            "WorldgenOverride" => self.typed::<config::WorldgenOverride>()?.render(),
            "LevelDataOverride" => self.typed::<config::LevelDataOverride>()?.render(),
            "ModOverrides" => self.typed::<config::ModOverrides>()?.render(),
            "ModSettings" => self.typed::<config::ModSettings>()?.render(),
            "WorkshopDownloads" => self.typed::<config::WorkshopDownloads>()?.render(),
            _ => return Err(invalid("this model has no standalone native file")),
        }
        .map_err(py_error)
    }

    fn to_files(&self) -> PyResult<BTreeMap<String, Vec<u8>>> {
        self.cluster()?
            .to_files()
            .map_err(py_error)?
            .into_iter()
            .map(|(path, bytes)| {
                path.into_os_string()
                    .into_string()
                    .map(|path| (path, bytes))
                    .map_err(|_| invalid("configuration path is not UTF-8"))
            })
            .collect()
    }

    #[pyo3(signature = (directory, *, replace_permissions=false))]
    fn save(
        &self,
        py: Python<'_>,
        directory: PathBuf,
        replace_permissions: bool,
    ) -> PyResult<Vec<PathBuf>> {
        let cluster = self.cluster()?;
        py.detach(|| {
            cluster.save_with(
                directory,
                if replace_permissions {
                    PermissionFiles::ReplaceOffline
                } else {
                    PermissionFiles::Preserve
                },
            )
        })
        .map_err(py_error)
    }

    #[staticmethod]
    fn compose(parts: Vec<PyRef<'_, Configuration>>) -> PyResult<Self> {
        let parts = parts
            .iter()
            .map(|part| {
                if part.model != "RoomPreset" {
                    return Err(invalid("compose requires RoomPreset values"));
                }
                native::RoomPreset::from_ref(&part.value).map_err(error)
            })
            .collect::<PyResult<Vec<_>>>()?;
        native::RoomPreset::compose(&parts)
            .map(|preset| Self::snapshot("RoomPreset", preset.into_value()))
            .map_err(error)
    }

    #[pyo3(signature = (*, token=None, cluster_key=None, settings=None))]
    fn build(
        &self,
        token: Option<&str>,
        cluster_key: Option<&str>,
        settings: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        if self.model != "RoomPreset" {
            return Err(invalid("build requires a RoomPreset"));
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

fn room_record(py: Python<'_>, name: &str, value: PyJson) -> PyResult<Py<PyAny>> {
    Ok(py
        .import("dst_server.rooms")?
        .getattr(name)?
        .call_method1("from_dict", (value,))?
        .unbind())
}

#[derive(Clone)]
#[pyclass(module = "dst_server._native", frozen)]
pub(crate) struct Room {
    pub(crate) inner: rooms::Room,
}

#[pymethods]
impl Room {
    #[new]
    #[pyo3(signature = (*, number, cluster, template=None, policy=None, deployment=None))]
    fn new(
        py: Python<'_>,
        #[pyo3(from_py_with = self::number)] number: u16,
        cluster: &Bound<'_, PyAny>,
        template: Option<&str>,
        policy: Option<&Bound<'_, PyAny>>,
        deployment: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let data = PyDict::new(py);
        data.set_item("number", number)?;
        data.set_item("cluster", cluster)?;
        data.set_item("template", template)?;
        if let Some(policy) = policy {
            data.set_item("policy", policy)?;
        }
        if let Some(deployment) = deployment {
            data.set_item("deployment", deployment)?;
        }
        rooms::Room::from_value(JsonInput::Model("Room").read(data.as_any())?)
            .map(|inner| Self { inner })
            .map_err(error)
    }

    #[getter]
    fn number(&self) -> u16 {
        self.inner.number
    }

    #[getter]
    fn cluster(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Configuration::from_cluster(&self.inner.cluster).into_python(py)
    }

    /// Return only public settings and mapped game ports, never connection secrets.
    #[pyo3(signature = (address=None))]
    fn public_info(&self, py: Python<'_>, address: Option<&str>) -> PyResult<Py<PyAny>> {
        let info = PyJson::serialize(self.inner.public_info(address).map_err(error)?)?;
        room_record(py, "RoomInfo", info)
    }

    fn to_dict(&self) -> PyJson {
        PyJson(native::redact(self.inner.as_value()))
    }

    fn _spec(&self) -> PyJson {
        let mut data = self.inner.as_value();
        data["cluster"] = self.inner.cluster.as_value();
        data.as_object_mut().unwrap().remove("number");
        PyJson(data)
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

    fn path(&self, #[pyo3(from_py_with = self::number)] number: u16) -> PyResult<PathBuf> {
        self.inner.path(number).map_err(error)
    }

    fn numbers(&self, py: Python<'_>) -> PyResult<Vec<u16>> {
        py.detach(|| self.inner.numbers()).map_err(error)
    }

    fn load(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = self::number)] number: u16,
    ) -> PyResult<Room> {
        py.detach(|| self.inner.load(number))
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

    fn preset(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let preset = self.inner.preset(name).map_err(py_error)?;
        Configuration::snapshot("RoomPreset", preset.to_value()).into_python(py)
    }

    fn room_numbers(&self) -> Vec<u16> {
        self.inner.room_numbers()
    }

    #[pyo3(signature = (name, *, number=None, token=None, cluster_key=None, settings=None))]
    fn build_template(
        &self,
        py: Python<'_>,
        name: &str,
        number: Option<&Bound<'_, PyAny>>,
        token: Option<&str>,
        cluster_key: Option<&str>,
        settings: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let number = number.map(self::number).transpose()?.unwrap_or(0);
        let settings = settings_patch(settings, cluster_key)?;
        let cluster = self
            .inner
            .build_template_with(
                name,
                rooms::TemplateOptions {
                    number,
                    token,
                    cluster_key,
                    settings,
                },
            )
            .map_err(py_error)?;
        Configuration::from_config(&cluster).into_python(py)
    }

    #[pyo3(signature = (number, *, token=None, cluster_key=None))]
    fn fleet_room(
        &self,
        #[pyo3(from_py_with = self::number)] number: u16,
        token: Option<&str>,
        cluster_key: Option<&str>,
    ) -> PyResult<Room> {
        let inner = self
            .inner
            .fleet_room(number, token, cluster_key)
            .map_err(error)?;
        Ok(Room { inner })
    }

    fn room_name(&self, #[pyo3(from_py_with = self::number)] number: u16) -> PyResult<String> {
        self.inner.room_name(number).map_err(error)
    }

    fn room_schedule(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = self::number)] number: u16,
    ) -> PyResult<Option<Py<PyAny>>> {
        self.inner
            .room_schedule(number)
            .map_err(error)?
            .map(|(label, window)| {
                let mut data = PyJson::serialize(window)?;
                data.0["label"] = label.into();
                room_record(py, "RoomSchedule", data)
            })
            .transpose()
    }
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

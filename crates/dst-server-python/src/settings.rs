//! Python conversion only; validation and native file operations live in the core.

use std::{collections::BTreeMap, path::PathBuf};

use dst_server::{
    annotations,
    files::{self, PermissionFiles, RoomLock, RoomReader},
    lua, rooms, scripts, settings as native,
};
use pyo3::{
    exceptions::PyValueError,
    prelude::*,
    types::{PyDict, PyMapping, PySequence},
};
use serde_json::{Map, Value, json};

use crate::{PyJson, anyhow_error as error, bounded_int, from_python, register_module};

fn settings_patch(source: &Bound<'_, PyAny>) -> PyResult<Map<String, Value>> {
    match from_python(source)? {
        Value::Object(fields) => Ok(fields),
        _ => Err(PyValueError::new_err(
            "settings overrides must be a mapping",
        )),
    }
}

fn configuration_input(model: &str, source: &Bound<'_, PyAny>) -> PyResult<Value> {
    let mut value = from_python(source)?;
    if matches!(model, "WorldgenOverride" | "LevelDataOverride")
        && let Ok(fields) = source.cast::<PyMapping>()
        && fields.contains("overrides")?
        && let Ok(overrides) = fields
            .get_item("overrides")?
            .extract::<PyRef<'_, Configuration>>()
    {
        let kind = match overrides.model.as_str() {
            "WorldOverrides" => "world",
            "ForestOverrides" => "forest",
            "CaveOverrides" => "cave",
            "QuagmireOverrides" => "quagmire",
            "LavaArenaOverrides" => "lavaarena",
            "CustomWorldOverrides" => "custom",
            "_LoadedForestOverrides" => "loaded_forest",
            "_LoadedCaveOverrides" => "loaded_cave",
            _ => {
                return Err(PyValueError::new_err(
                    "overrides requires a world override model",
                ));
            }
        };
        value["overrides"] = json!({"kind":kind,"values":overrides.value});
    }
    Ok(value)
}

fn extend_object(
    target: &mut Value,
    fields: Option<&Bound<'_, PyDict>>,
    model: Option<&str>,
    object_error: &str,
) -> PyResult<()> {
    let object = target
        .as_object_mut()
        .ok_or_else(|| PyValueError::new_err(object_error.to_owned()))?;
    if let Some(fields) = fields {
        let converted = match model {
            Some(model) => configuration_input(model, fields.as_any())?,
            None => from_python(fields.as_any())?,
        };
        if let Value::Object(entries) = converted {
            object.extend(entries);
        }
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

pub(crate) fn configuration_value(value: &Bound<'_, PyAny>) -> Option<Value> {
    value
        .extract::<PyRef<'_, Configuration>>()
        .ok()
        .map(|value| value.value.clone())
}

fn check_typed<T>(
    value: &Value,
    message: &str,
    validate: impl FnOnce(&T) -> anyhow::Result<()>,
) -> PyResult<()>
where
    T: serde::de::DeserializeOwned,
{
    let parsed: T = serde_json::from_value(value.clone())
        .map_err(|_| PyValueError::new_err(message.to_owned()))?;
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
    let parsed: T = serde_json::from_value(value.clone())
        .map_err(|_| PyValueError::new_err(message.to_owned()))?;
    Ok(serde_json::to_value(parsed).unwrap())
}

macro_rules! render_native_model {
    ($model:expr, $value:expr, $($name:literal => $ty:path),+ $(,)?) => {
        match $model {
            $($name => <$ty>::from_value($value.clone()).and_then(|v| v.render()),)+
            _ => unreachable!(),
        }
    };
}

#[derive(Clone)]
#[pyclass(name = "Configuration", module = "dst_server._native", frozen)]
pub(crate) struct Configuration {
    pub(crate) model: String,
    pub(crate) value: Value,
}

impl Configuration {
    pub(crate) fn from_cluster(cluster: native::ClusterConfig) -> Self {
        Self {
            model: "ClusterConfig".into(),
            value: cluster.into_value(),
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
            .map(|value| configuration_input(model, value))
            .transpose()?
            .unwrap_or_else(|| json!({}));
        extend_object(
            &mut value,
            fields,
            Some(model),
            "configuration must be an object",
        )?;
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
            Some(&self.model),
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
        .map(Self::from_cluster)
        .map_err(error)
    }

    #[pyo3(signature = (*, multi_shard=false))]
    fn render(&self, multi_shard: bool) -> PyResult<String> {
        match self.model.as_str() {
            "ClusterSettings" | "ShardSettings" => {
                native::render_ini(&self.model, &self.value, multi_shard)
            }
            "WorldgenOverride" | "LevelDataOverride" | "ModOverrides" | "ModSettings"
            | "WorkshopDownloads" => render_native_model!(
                self.model.as_str(),
                self.value,
                "WorldgenOverride" => native::WorldgenOverride,
                "LevelDataOverride" => native::LevelDataOverride,
                "ModOverrides" => native::ModOverrides,
                "ModSettings" => native::ModSettings,
                "WorkshopDownloads" => native::WorkshopDownloads,
            ),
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
        let files = native::ClusterConfig::from_value(self.value.clone())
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
        let cluster = native::ClusterConfig::from_value(self.value.clone()).map_err(error)?;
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
                native::RoomPreset::from_value(part.value.clone()).map_err(error)
            })
            .collect::<PyResult<Vec<_>>>()?;
        native::RoomPreset::compose(&parts)
            .map(|value| Self {
                model: "RoomPreset".into(),
                value: value.into_value(),
            })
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
        let settings = settings.map(settings_patch).transpose()?;
        native::RoomPreset::from_value(self.value.clone())
            .and_then(|preset| preset.build(token, cluster_key, settings))
            .map(Self::from_cluster)
            .map_err(error)
    }

    fn __repr__(&self) -> String {
        format!("{}({})", self.model, native::redact(self.value.clone()))
    }
}

#[derive(Clone)]
#[pyclass(name = "Room", module = "dst_server._native", frozen)]
pub(crate) struct Room {
    pub(crate) inner: rooms::Room,
}

#[pymethods]
impl Room {
    #[new]
    #[pyo3(signature = (value=None, **fields))]
    fn new(value: Option<&Bound<'_, PyAny>>, fields: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let mut value = value
            .map(from_python)
            .transpose()?
            .unwrap_or_else(|| json!({}));
        if fields.is_some() {
            extend_object(&mut value, fields, None, "room must be an object")?;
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
        Configuration::from_cluster(self.inner.cluster.clone())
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
                value.map(from_python).transpose()?.unwrap_or(Value::Null),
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
        let mut pointers = Vec::new();
        let mut values = Vec::new();
        if let Some(sequence) = changes {
            let mut nodes = 1; // Include the outer sequence in the JSON conversion budget.
            for pair in sequence.try_iter()? {
                let Value::Array(mut pair) = crate::read_json_value(&pair?, 1, &mut nodes)? else {
                    return Err(PyValueError::new_err(
                        "changes must contain (pointer,value) pairs",
                    ));
                };
                if pair.len() != 2 {
                    return Err(PyValueError::new_err(
                        "changes must contain (pointer,value) pairs",
                    ));
                }
                let value = pair.pop().unwrap();
                let Value::String(pointer) = pair.pop().unwrap() else {
                    return Err(PyValueError::new_err("JSON Pointer must be text"));
                };
                pointers.push(pointer);
                values.push(value);
            }
        }
        let borrowed: Vec<(&str, Value)> =
            pointers.iter().map(String::as_str).zip(values).collect();
        let unset = unset.unwrap_or_default();
        self.inner
            .edit_many(
                &borrowed,
                &unset.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .map(|inner| Self { inner })
            .map_err(error)
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[derive(Clone)]
#[pyclass(name = "RoomStore", module = "dst_server._native", frozen)]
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

#[pyfunction]
fn template_names() -> Vec<&'static str> {
    rooms::template_names()
}
#[pyfunction]
fn preset_names() -> Vec<&'static str> {
    rooms::preset_names()
}
#[pyfunction]
fn preset(name: &str) -> PyResult<Configuration> {
    rooms::preset(name)
        .map(|value| Configuration {
            model: "RoomPreset".into(),
            value: value.into_value(),
        })
        .map_err(error)
}
#[pyfunction]
fn room_numbers() -> Vec<u16> {
    rooms::room_numbers()
}
#[pyfunction]
#[pyo3(signature = (name, *, number=None, token="", cluster_key=None, settings=None))]
fn build_template(
    name: &str,
    number: Option<&Bound<'_, PyAny>>,
    token: &str,
    cluster_key: Option<&str>,
    settings: Option<&Bound<'_, PyAny>>,
) -> PyResult<Configuration> {
    let number = number.map(self::number).transpose()?.unwrap_or(0);
    let settings = settings.map(settings_patch).transpose()?;
    rooms::build_template(name, number, token, cluster_key, settings)
        .map(Configuration::from_cluster)
        .map_err(error)
}
#[pyfunction]
#[pyo3(signature = (room_number, *, token="", cluster_key=None))]
fn fleet_room(
    #[pyo3(from_py_with = number)] room_number: u16,
    token: &str,
    cluster_key: Option<&str>,
) -> PyResult<Room> {
    rooms::fleet_room(room_number, token, cluster_key)
        .map(|inner| Room { inner })
        .map_err(error)
}
#[pyfunction]
fn room_name(#[pyo3(from_py_with = number)] room_number: u16) -> PyResult<String> {
    rooms::room_name(room_number).map_err(error)
}
#[pyfunction]
fn room_schedule(
    #[pyo3(from_py_with = number)] room_number: u16,
) -> PyResult<Option<(&'static str, u8, u8)>> {
    rooms::room_schedule(room_number).map_err(error)
}

#[pyfunction]
fn build_bundle(py: Python<'_>, source: PathBuf, output: PathBuf) -> PyResult<PyJson> {
    let bundle = py
        .detach(|| scripts::build_bundle(source, output))
        .map_err(error)?;
    PyJson::serialize_with(bundle, "bundle result is not JSON")
}
#[pyfunction]
#[pyo3(signature = (path, *, source=None))]
fn verify_bundle(py: Python<'_>, path: PathBuf, source: Option<PathBuf>) -> PyResult<PyJson> {
    let bundle = py
        .detach(|| scripts::verify_bundle(path, source.as_deref()))
        .map_err(error)?;
    PyJson::serialize_with(bundle, "bundle result is not JSON")
}
#[pyfunction]
fn generate_components(py: Python<'_>, directory: PathBuf) -> PyResult<String> {
    py.detach(|| annotations::generate_components(directory))
        .map_err(error)
}
#[pyfunction]
fn generate_modutil(py: Python<'_>, path: PathBuf) -> PyResult<String> {
    py.detach(|| annotations::generate_modutil(path))
        .map_err(error)
}
#[pyfunction]
fn parse_component(
    source: &str,
    filename: &str,
    class_name: &str,
    folder_name: &str,
) -> PyResult<(Vec<String>, Vec<String>)> {
    annotations::parse_component(source, filename, class_name, folder_name).map_err(error)
}
#[pyfunction]
fn parse_modutil(source: &str, filename: &str) -> PyResult<Vec<String>> {
    annotations::parse_modutil(source, filename).map_err(error)
}
#[pyfunction]
fn parse_lua_literal(source: &str) -> PyResult<PyJson> {
    lua::parse_literal(source).map(PyJson).map_err(error)
}
#[pyfunction]
fn parse_lua_return_table(source: &str) -> PyResult<PyJson> {
    lua::parse_return_table(source).map(PyJson).map_err(error)
}
#[pyfunction]
fn render_lua_literal(value: &Bound<'_, PyAny>) -> PyResult<String> {
    lua::render_literal(&from_python(value)?).map_err(error)
}

pub(crate) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    register_module! {
        module;
        classes: [Configuration, Room, RoomStore];
        functions: [
            template_names,
            preset_names,
            preset,
            room_numbers,
            build_template,
            fleet_room,
            room_name,
            room_schedule,
            build_bundle,
            verify_bundle,
            generate_components,
            generate_modutil,
            parse_component,
            parse_modutil,
            parse_lua_literal,
            parse_lua_return_table,
            render_lua_literal,
        ];
    }
}

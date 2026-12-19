use std::{borrow::Borrow, path::PathBuf, time::Duration};

use dst_server::{runtime::model, runtime::rpc};
use pyo3::{
    exceptions::{PyException, PyTypeError},
    prelude::*,
    types::{
        PyAny, PyBool, PyDict, PyFloat, PyInt, PyList, PyMapping, PySequence, PyString, PyTuple,
    },
};
use pyo3_async_runtimes::tokio::future_into_py;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Number, Value, json};

mod activity;
mod archive;
mod assets;
mod events;
mod external;
mod host;
mod logs;
mod maps;
mod remote;
mod saves;
mod settings;
mod steam;

pyo3::create_exception!(_native, DstError, PyException);
pyo3::create_exception!(_native, GenerationExhaustedError, DstError);

fn invalid_argument(message: impl Into<String>) -> PyErr {
    py_error(model::Error::new(model::ErrorCode::Invalid, message))
}

fn duration(value: Option<&Bound<'_, PyAny>>, field: &str) -> PyResult<Option<Duration>> {
    value
        .map(|value| {
            value
                .extract::<f64>()
                .ok()
                .filter(|_| !value.is_instance_of::<PyBool>())
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                .ok_or_else(|| {
                    py_error(dst_server::Error::invalid(
                        field,
                        "expected a finite duration in seconds",
                    ))
                })
        })
        .transpose()
}

fn positive_duration(value: Option<&Bound<'_, PyAny>>, field: &str) -> PyResult<Option<Duration>> {
    match duration(value, field)? {
        Some(Duration::ZERO) => Err(py_error(dst_server::Error::invalid(
            field,
            "duration must be positive",
        ))),
        timeout => Ok(timeout),
    }
}

/// JSON value converted to Python objects directly via `IntoPyObject`.
pub(crate) struct PyJson<T = Value>(pub T);

impl PyJson {
    pub(crate) fn serialize(value: impl Serialize) -> PyResult<Self> {
        serde_json::to_value(value)
            .map(Self)
            .map_err(|error| invalid_argument(error.to_string()))
    }

    pub(crate) fn serialize_with(value: impl Serialize, message: &str) -> PyResult<Self> {
        serde_json::to_value(value)
            .map(Self)
            .map_err(|_| invalid_argument(message))
    }
}

impl<'py, T: Borrow<Value>> IntoPyObject<'py> for PyJson<T> {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> Result<Self::Output, Self::Error> {
        to_python(py, self.0.borrow())
    }
}

pub(crate) fn deserialize_py<T: DeserializeOwned>(value: &Bound<'_, PyAny>) -> PyResult<T> {
    JsonInput::Plain.deserialize(value)
}

pub(crate) fn parse_enum<T: DeserializeOwned>(value: &str) -> PyResult<T> {
    use serde::de::IntoDeserializer;
    T::deserialize(value.into_deserializer())
        .map_err(|err: serde::de::value::Error| invalid_argument(err.to_string()))
}

pub(crate) fn bounded_int<T: TryFrom<u64>>(
    value: &Bound<'_, PyAny>,
    min: u64,
    max: u64,
    message: &str,
) -> PyResult<T> {
    if !value.is_instance_of::<PyBool>() {
        match value.extract::<u64>() {
            Ok(n) if (min..=max).contains(&n) => {
                if let Ok(number) = T::try_from(n) {
                    return Ok(number);
                }
            }
            Err(error)
                if !error.is_instance_of::<PyTypeError>(value.py())
                    && !error.is_instance_of::<pyo3::exceptions::PyOverflowError>(value.py()) =>
            {
                return Err(error);
            }
            _ => {}
        }
    }
    Err(invalid_argument(message))
}

pub(crate) fn optional_uint<T: TryFrom<u64>>(
    value: Option<&Bound<'_, PyAny>>,
    max: u64,
    field: &str,
) -> PyResult<Option<T>> {
    value
        .map(|v| {
            bounded_int(
                v,
                0,
                max,
                &format!("{field} must be a non-negative integer"),
            )
        })
        .transpose()
}

pub(crate) async fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> PyResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| {
            py_error(model::Error::new(
                model::ErrorCode::Internal,
                error.to_string(),
            ))
        })?
        .map_err(anyhow_error)
}

fn error_fields(py: Python<'_>, result: PyErr, error: model::Error) -> PyErr {
    let instance = result.value(py);
    let _ = instance.setattr("submitted", error.submitted());
    let _ = instance.setattr("code", PyJson(serde_json::json!(error.code)));
    let _ = instance.setattr("details", PyJson(error.details()));
    let _ = instance.setattr("message", error.message);
    result
}

pub(crate) fn py_error(error: model::Error) -> PyErr {
    let exception = if error.is_generation_exhausted() {
        GenerationExhaustedError::new_err(error.message.clone())
    } else {
        DstError::new_err(error.message.clone())
    };
    Python::attach(|py| error_fields(py, exception, error))
}

pub(crate) fn anyhow_error(error: impl Into<model::Error>) -> PyErr {
    py_error(error.into())
}

pub(crate) fn from_python(value: &Bound<'_, PyAny>) -> PyResult<Value> {
    JsonInput::Plain.read(value)
}

const MAX_ITEMS: usize = 65_536;

#[derive(Clone, Copy)]
enum JsonInput<'a> {
    Plain,
    IntegerKeys,
    Model(&'a str),
    Map(&'static str),
    List(&'static str),
    Changes,
    Change,
    Unset,
}

impl JsonInput<'_> {
    fn read(self, value: &Bound<'_, PyAny>) -> PyResult<Value> {
        read_json_fields(value, 0, &mut 0, MAX_ITEMS, self)
    }

    fn deserialize<T: DeserializeOwned>(self, value: &Bound<'_, PyAny>) -> PyResult<T> {
        serde_json::from_value(self.read(value)?)
            .map_err(|error| invalid_argument(error.to_string()))
    }
}

fn count_node(depth: usize, count: &mut usize, max: usize) -> PyResult<()> {
    *count += 1;
    if depth > 64 || *count > max {
        return Err(invalid_argument("value exceeds nesting or item limit"));
    }
    Ok(())
}

// Embedded configurations share the same budget as their equivalent mappings.
fn count_configuration(value: &Value, depth: usize, count: &mut usize, max: usize) -> PyResult<()> {
    count_node(depth, count, max)?;
    match value {
        Value::Object(fields) => fields
            .values()
            .try_for_each(|v| count_configuration(v, depth + 1, count, max)),
        Value::Array(items) => items
            .iter()
            .try_for_each(|v| count_configuration(v, depth + 1, count, max)),
        _ => Ok(()),
    }
}

fn read_json_fields(
    value: &Bound<'_, PyAny>,
    depth: usize,
    count: &mut usize,
    max: usize,
    input: JsonInput<'_>,
) -> PyResult<Value> {
    let snapshot = if matches!(input, JsonInput::Model(_)) {
        value.getattr_opt("_native")?
    } else {
        None
    };
    if let Ok(config) = snapshot
        .as_ref()
        .unwrap_or(value)
        .cast::<settings::Configuration>()
    {
        let value = input.configuration(config.get())?;
        count_configuration(&value, depth, count, max)?;
        return Ok(value);
    }
    count_node(depth, count, max)?;
    if matches!(input, JsonInput::Model("Policy")) && value.cast::<PyMapping>().is_err() {
        return Err(invalid_argument("policy must be a Policy or a mapping"));
    }
    if value.is_none() {
        return Ok(Value::Null);
    }
    if value.is_instance_of::<PyBool>() {
        return Ok(Value::Bool(value.extract()?));
    }
    if value.is_instance_of::<PyInt>() {
        let number = value
            .str()?
            .to_str()?
            .parse::<Number>()
            .map_err(|_| invalid_argument("invalid integer"))?;
        return Ok(Value::Number(number));
    }
    if value.is_instance_of::<PyFloat>() {
        return Number::from_f64(value.extract()?)
            .map(Value::Number)
            .ok_or_else(|| invalid_argument("numbers must be finite"));
    }
    if let Ok(text) = value.cast::<PyString>() {
        return Ok(Value::String(text.to_str()?.to_owned()));
    }
    if let Ok(object) = value.cast::<PyMapping>() {
        let mut result = Map::new();
        let mut payload = None;
        for key in object.try_iter()? {
            let key = key?;
            let name = if let Ok(text) = key.cast::<PyString>() {
                text.to_str()?.to_owned()
            } else if matches!(input, JsonInput::IntegerKeys) && key.is_instance_of::<PyInt>() {
                key.str()?.to_str()?.to_owned()
            } else {
                return Err(PyTypeError::new_err("object keys must be strings"));
            };
            let serde_json::map::Entry::Vacant(entry) = result.entry(name) else {
                return Err(invalid_argument("duplicate JSON key"));
            };
            let item = object.get_item(&key)?;
            // The tag may follow its payload. Read each Python mapping entry only once.
            if matches!(
                (input, entry.key().as_str()),
                (JsonInput::Model("Request"), "arguments")
                    | (JsonInput::Model("WorldValues"), "values")
            ) {
                payload = Some((entry.key().clone(), item));
                entry.insert(Value::Null);
                continue;
            }
            let field = read_json_fields(&item, depth + 1, count, max, input.field(entry.key()))?;
            entry.insert(field);
        }
        if let Some((key, item)) = payload {
            let child = input.payload(&result);
            result.insert(key, read_json_fields(&item, depth + 1, count, max, child)?);
        }
        return Ok(Value::Object(result));
    }
    if value.is_instance_of::<PyList>()
        || value.is_instance_of::<PyTuple>()
        || matches!(input, JsonInput::Changes | JsonInput::Unset)
            && value.cast::<PySequence>().is_ok()
    {
        let mut result = Vec::new();
        for item in value.try_iter()? {
            let child = input.item(&result);
            result.push(read_json_fields(&item?, depth + 1, count, max, child)?);
        }
        return Ok(Value::Array(result));
    }
    Err(PyTypeError::new_err(
        "expected None, bool, number, text, list, tuple or mapping",
    ))
}

fn to_python<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Null => py.None().into_bound(py),
        Value::Bool(value) => value.into_pyobject(py)?.to_owned().into_any(),
        Value::String(value) => value.into_pyobject(py)?.into_any(),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                value.into_pyobject(py)?.into_any()
            } else if let Some(value) = value.as_u64() {
                value.into_pyobject(py)?.into_any()
            } else if value.as_str().contains(['.', 'e', 'E']) {
                value
                    .as_f64()
                    .ok_or_else(|| invalid_argument("numbers must be finite"))?
                    .into_pyobject(py)?
                    .into_any()
            } else {
                py.get_type::<PyInt>().call1((value.as_str(),))?
            }
        }
        Value::Array(values) => PyList::new(py, values.iter().map(PyJson))?.into_any(),
        Value::Object(values) => {
            let result = PyDict::new(py);
            for (key, value) in values {
                result.set_item(key, PyJson(value))?;
            }
            result.into_any()
        }
    })
}

#[pyclass(module = "dst_server._native")]
struct Client {
    inner: dst_server::AgentClient,
}

#[pymethods]
impl Client {
    #[staticmethod]
    fn connect(py: Python<'_>, path: PathBuf) -> PyResult<Bound<'_, PyAny>> {
        future_into_py(py, async move {
            let inner = dst_server::AgentClient::connect(path)
                .await
                .map_err(py_error)?;
            Ok(Client { inner })
        })
    }

    #[pyo3(signature = (method, arguments=None, *, shard=None, timeout=None, typed=false))]
    #[allow(clippy::too_many_arguments)]
    fn call<'py>(
        &self,
        py: Python<'py>,
        method: &str,
        arguments: Option<&Bound<'_, PyAny>>,
        shard: Option<String>,
        timeout: Option<&Bound<'_, PyAny>>,
        typed: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let timeout = duration(timeout, "timeout")?.map(|value| value.as_secs_f64());
        let arguments = arguments
            .map(|value| JsonInput::arguments(method).read(value))
            .transpose()?
            .unwrap_or_else(|| json!({}));
        let request = model::Request::from_arguments(method, arguments).map_err(|_| {
            invalid_argument("invalid method or arguments, see describe() for the request schema")
        })?;
        let method = request.metadata();
        let envelope = model::Envelope {
            target: shard.map_or(model::Target::Room, model::Target::Shard),
            request,
            timeout,
        };
        envelope.validate().map_err(py_error)?;
        let client = self.inner.clone();
        future_into_py(py, async move {
            let reply = client.call(envelope).await.map_err(py_error)?;
            let value = match reply {
                // The editable SDK configuration is the only trusted readback.
                dst_server::client::RoomReply::Configuration(config) if typed => json!({
                    "cluster": config.cluster.to_value(),
                    "template": config.template,
                    "policy": config.policy,
                }),
                reply if typed => reply.into_typed_value(method).map_err(py_error)?,
                reply => reply.into_value().map_err(py_error)?,
            };
            Ok(PyJson(value))
        })
    }

    #[pyo3(signature = (settings, *, timeout=None))]
    fn patch_config<'py>(
        &self,
        py: Python<'py>,
        settings: &Bound<'_, PyAny>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let settings = JsonInput::Model("ClusterSettings").deserialize(settings)?;
        let mut client = self.inner.clone();
        client.defaults.command_timeout = positive_duration(timeout, "timeout")?;
        future_into_py(py, async move {
            PyJson::serialize(client.patch_config(&settings).await.map_err(py_error)?)
        })
    }

    fn describe<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let client = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(client.describe().await.map_err(py_error)?)
        })
    }

    fn subscribe<'py>(&self, py: Python<'py>, kind: &str) -> PyResult<Bound<'py, PyAny>> {
        let kind = kind.parse().map_err(py_error)?;
        let client = self.inner.clone();
        future_into_py(py, async move {
            let inner = client.subscribe(kind).await.map_err(py_error)?;
            Ok(Subscription { inner, kind })
        })
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let client = self.inner.clone();
        future_into_py(py, async move { client.close().await.map_err(py_error) })
    }
}

#[pyclass(module = "dst_server._native")]
struct Subscription {
    inner: rpc::Subscription,
    kind: rpc::StreamKind,
}

fn batch_size(value: &Bound<'_, PyAny>) -> PyResult<u16> {
    bounded_int(value, 1, 512, "max_items must be in 1..=512")
}

#[pymethods]
impl Subscription {
    #[pyo3(signature = (max_items=512))]
    fn next<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = batch_size)] max_items: u16,
    ) -> PyResult<Bound<'py, PyAny>> {
        let subscription = self.inner.clone();
        future_into_py(py, async move {
            let batch = subscription.next_with(max_items).await.map_err(py_error)?;
            Ok(PyJson(Value::from_iter([
                ("records", Value::Array(batch.records)),
                ("dropped", batch.dropped.into()),
                ("closed", batch.closed.into()),
            ])))
        })
    }

    fn next_history<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = batch_size)] max_items: u16,
        filter: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let kind = self.kind;
        if matches!(kind, rpc::StreamKind::Logs) {
            return Err(invalid_argument("history requires events or lifecycle"));
        }
        let filter = logs::event_filter(filter)?;
        let subscription = self.inner.clone();
        future_into_py(py, async move {
            let batch = subscription.next_with(max_items).await.map_err(py_error)?;
            logs::live_batch(batch, &filter, kind)
        })
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let subscription = self.inner.clone();
        future_into_py(
            py,
            async move { subscription.close().await.map_err(py_error) },
        )
    }
}

#[pyfunction]
#[pyo3(signature = (scope="room"))]
fn describe(scope: &str) -> PyResult<PyJson> {
    let scope = match scope {
        "room" => model::Scope::Room,
        "shard" => model::Scope::Shard,
        _ => return Err(invalid_argument("scope must be room or shard")),
    };
    PyJson::serialize(model::describe(scope))
}

#[pyfunction]
fn inspect(py: Python<'_>, directory: PathBuf) -> PyResult<PyJson> {
    let cluster = py
        .detach(|| dst_server::runtime::discover(directory))
        .map_err(anyhow_error)?;
    PyJson::serialize(cluster)
}

#[pyfunction]
fn run_cli(py: Python<'_>, arguments: Vec<std::ffi::OsString>) -> u8 {
    py.detach(move || {
        dst_server::tools::run_cli(std::iter::once("dst-server".into()).chain(arguments))
    })
}

/// Set the proxy for future clients and uploads. None restores the environment.
#[pyfunction]
#[pyo3(signature = (proxy=None))]
fn set_default_proxy(proxy: Option<String>) -> PyResult<()> {
    dst_server::set_default_proxy(proxy.map_or(dst_server::Proxy::Environment, Into::into))
        .map_err(py_error)
}

#[pymodule]
mod _native {
    #[pymodule_export]
    const MAX_PUBLISHED_FILES: usize = dst_server::steam::MAX_PUBLISHED_FILES;

    #[pymodule_export]
    const MAX_ROOM_SLOT: u16 = dst_server::rooms::MAX_ROOM_SLOT;

    #[pymodule_export]
    const DEFAULT_HISTORY_PAGE_SIZE: usize = dst_server::history::DEFAULT_PAGE_SIZE;

    #[pymodule_export]
    const NETDATA_CONCURRENCY: usize = dst_server::logs::NETDATA_CONCURRENCY;

    #[pymodule_export]
    const NETDATA_LIMIT: usize = dst_server::logs::NETDATA_LIMIT;

    #[pymodule_export]
    const LOG_RECORD_BYTES: usize = dst_server::logs::RECORD_BYTES;

    #[pymodule_export]
    const LOG_OUTPUT_BYTES: usize = dst_server::logs::OUTPUT_BYTES;

    #[pymodule_export]
    const DEFAULT_LOG_TIMEOUT: f64 = dst_server::logs::DEFAULT_TIMEOUT.as_secs_f64();

    #[pymodule_export]
    use super::{
        Client, DstError, GenerationExhaustedError, Subscription,
        activity::{backup_activity, get_player_stats, read_activity, restore_activity},
        archive::{ClusterArchive, ImportedCluster, Upload, export_archive, import_archive},
        assets::{
            AssetStore, PoCatalog, bitmap_to_ktex, extract_fsb, extract_scripts, inspect_anim,
            inspect_fsb, inspect_ktex, ktex_to_bitmap, pack_atlas, parse_atlas, parse_characters,
            parse_loading_screens, parse_loot_tables, parse_recipes, parse_scrapbook, parse_skins,
            parse_tech_tree, render_anim, render_atlas_xml, slice_atlas, transcode_fsb,
        },
        describe,
        events::{event_capture, event_names, validate_coverage, validate_event},
        external::{KleiClient, parse_room_data, parse_room_progress},
        host::{_snapshot, Host, OperationSnapshot},
        inspect,
        logs::{
            JournalCursorError, JournalLogs, JournalStream, LogProcessError, NetdataLogs,
            decode_room_message, event_userid_fields, normalize_event_filter, reconcile_history,
        },
        maps::{
            Component, DistanceField, GameEngine, GenerationBatch, Generator, LocationScore,
            MapView, Region, Square, cave_story, choose_layouts, choose_tasks, compare_generated,
            map_distance, map_migrations, map_search_batch, preview_batch, read_image_origin,
            read_map, refresh_maps, search_batch, start_export, story_batch, surface_roads,
            surface_sites, surface_story,
        },
        remote::RemoteHost,
        run_cli,
        saves::{
            Save, decode_klei, encode_klei, inspect_save, inspect_world, list_players,
            parse_player, parse_world, parse_world_entities, query_entities,
        },
        set_default_proxy,
        settings::{
            Catalog, Configuration, Room, RoomStore, build_bundle, generate_components,
            generate_modutil, parse_component, parse_lua_literal, parse_lua_return_table,
            parse_modutil, render_lua_literal, verify_bundle,
        },
        steam::SteamClient,
    };
}

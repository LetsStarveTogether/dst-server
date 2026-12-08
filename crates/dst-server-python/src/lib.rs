use std::{borrow::Borrow, path::PathBuf};

use dst_server::{model, rpc};
use pyo3::{
    exceptions::{
        PyException, PyOSError, PyRuntimeError, PyTimeoutError, PyTypeError, PyValueError,
    },
    prelude::*,
    types::{
        PyAny, PyBool, PyDict, PyFloat, PyInt, PyList, PyMapping, PySequence, PyString, PyTuple,
    },
};
use pyo3_async_runtimes::tokio::future_into_py;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Number, Value, json};

mod archive;
mod events;
mod external;
mod host;
mod logs;
mod maps;
mod remote;
mod settings;

pyo3::create_exception!(_native, DstError, PyException);

/// JSON value converted to Python objects directly via `IntoPyObject`.
pub(crate) struct PyJson<T = Value>(pub T);

impl PyJson {
    pub(crate) fn serialize(value: impl Serialize) -> PyResult<Self> {
        serde_json::to_value(value)
            .map(Self)
            .map_err(|error| PyValueError::new_err(error.to_string()))
    }

    pub(crate) fn serialize_with(value: impl Serialize, message: &str) -> PyResult<Self> {
        serde_json::to_value(value)
            .map(Self)
            .map_err(|_| PyValueError::new_err(message.to_owned()))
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

pub(crate) fn bounded_int<T: TryFrom<u64>>(
    value: &Bound<'_, PyAny>,
    min: u64,
    max: u64,
    message: &str,
) -> PyResult<T> {
    from_python(value)?
        .as_u64()
        .filter(|number| (min..=max).contains(number))
        .and_then(|number| T::try_from(number).ok())
        .ok_or_else(|| PyValueError::new_err(message.to_owned()))
}

pub(crate) async fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> PyResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| PyRuntimeError::new_err(error.to_string()))?
        .map_err(anyhow_error)
}

pub(crate) fn py_error(error: model::Error) -> PyErr {
    Python::attach(|py| {
        let result = DstError::new_err(error.message);
        let instance = result.value(py);
        let code = serde_json::to_value(error.code).unwrap();
        let _ = instance.setattr("code", code.as_str().unwrap());
        if let Ok(details) = PyJson::serialize(error.context) {
            let _ = instance.setattr("details", details);
        }
        result
    })
}

pub(crate) fn anyhow_error(error: anyhow::Error) -> PyErr {
    // A whole generation batch can share one initialization error.
    let error = error
        .downcast_ref::<std::sync::Arc<anyhow::Error>>()
        .map_or(&error, std::sync::Arc::as_ref);
    if let Some(error) = error.downcast_ref::<model::Error>() {
        py_error(error.clone())
    } else if error
        .downcast_ref::<tokio::time::error::Elapsed>()
        .is_some()
    {
        PyTimeoutError::new_err(error.to_string())
    } else if let Some(io) = error.downcast_ref::<std::io::Error>() {
        PyOSError::new_err((io.raw_os_error().unwrap_or(0), error.to_string()))
    } else {
        PyValueError::new_err(format!("{error:#}"))
    }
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
            .map_err(|error| PyValueError::new_err(error.to_string()))
    }
}

fn count_node(depth: usize, count: &mut usize, max: usize) -> PyResult<()> {
    *count += 1;
    if depth > 64 || *count > max {
        return Err(PyValueError::new_err("value exceeds nesting or item limit"));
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
    if let Ok(config) = value.cast::<settings::Configuration>() {
        let value = input.configuration(config.get())?;
        count_configuration(&value, depth, count, max)?;
        return Ok(value);
    }
    count_node(depth, count, max)?;
    if matches!(input, JsonInput::Model("Policy")) && value.cast::<PyMapping>().is_err() {
        return Err(PyValueError::new_err(
            "policy must be a Policy or a mapping",
        ));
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
            .map_err(|_| PyValueError::new_err("invalid integer"))?;
        return Ok(Value::Number(number));
    }
    if value.is_instance_of::<PyFloat>() {
        return Number::from_f64(value.extract()?)
            .map(Value::Number)
            .ok_or_else(|| PyValueError::new_err("numbers must be finite"));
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
                return Err(PyValueError::new_err("duplicate JSON key"));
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
                    .ok_or_else(|| PyValueError::new_err("numbers must be finite"))?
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
    inner: rpc::Client,
}

#[pymethods]
impl Client {
    #[staticmethod]
    fn connect(py: Python<'_>, path: PathBuf) -> PyResult<Bound<'_, PyAny>> {
        future_into_py(py, async move {
            let inner = rpc::Client::connect(path).await.map_err(py_error)?;
            Ok(Client { inner })
        })
    }

    #[pyo3(signature = (method, arguments=None, *, shard=None, timeout=None))]
    fn call<'py>(
        &self,
        py: Python<'py>,
        method: &str,
        arguments: Option<&Bound<'_, PyAny>>,
        shard: Option<String>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let arguments = arguments
            .map(|value| JsonInput::arguments(method).read(value))
            .transpose()?
            .unwrap_or_else(|| json!({}));
        let request = model::Request::from_arguments(method, arguments).map_err(|_| {
            PyValueError::new_err(
                "invalid method or arguments; use describe() for the request schema",
            )
        })?;
        let envelope = model::Envelope {
            target: shard.map_or(model::Target::Room, model::Target::Shard),
            request,
            timeout,
        };
        envelope.validate().map_err(py_error)?;
        let client = self.inner.clone();
        future_into_py(py, async move {
            let reply = client.call(envelope).await.map_err(py_error)?;
            reply.into_value().map(PyJson).map_err(py_error)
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

#[pymethods]
impl Subscription {
    #[pyo3(signature = (max_items=512))]
    fn next<'py>(&self, py: Python<'py>, max_items: u16) -> PyResult<Bound<'py, PyAny>> {
        let subscription = self.inner.clone();
        future_into_py(py, async move {
            let batch = subscription.next(max_items).await.map_err(py_error)?;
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
        max_items: u16,
        filter: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let lifecycle = match self.kind {
            rpc::StreamKind::Lifecycle => true,
            rpc::StreamKind::Events => false,
            rpc::StreamKind::Logs => {
                return Err(PyValueError::new_err(
                    "history requires events or lifecycle",
                ));
            }
        };
        let filter = logs::event_filter(filter)?;
        let subscription = self.inner.clone();
        future_into_py(py, async move {
            let batch = subscription.next(max_items).await.map_err(py_error)?;
            logs::live_batch(batch, &filter, lifecycle)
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
        _ => return Err(PyValueError::new_err("scope must be room or shard")),
    };
    PyJson::serialize(model::describe(scope))
}

#[pyfunction]
fn inspect(py: Python<'_>, directory: PathBuf) -> PyResult<PyJson> {
    let cluster = py
        .detach(|| dst_server::configuration::discover(directory))
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    PyJson::serialize(cluster)
}

#[pyfunction]
fn run_cli(py: Python<'_>, arguments: Vec<std::ffi::OsString>) -> u8 {
    py.detach(move || dst_server::cli::main(std::iter::once("dst-server".into()).chain(arguments)))
}

#[pymodule]
mod _native {
    #[pymodule_export]
    const MAX_ROOM_SLOT: u16 = dst_server::rooms::MAX_ROOM_SLOT;

    #[pymodule_export]
    use super::{
        Client, DstError, Subscription,
        archive::{ClusterArchive, ImportedCluster, Upload, export_archive, import_archive},
        describe,
        events::{event_capture, event_names, validate_coverage, validate_event},
        external::{KleiClient, parse_room_data, parse_room_progress},
        host::{_snapshot, Host, OperationSnapshot},
        inspect,
        logs::{
            JournalCursorError, JournalLogs, JournalStream, LogProcessError, NetdataLogs,
            decode_room_message, event_userid_fields, normalize_event_filter,
        },
        maps::{
            GenerationBatch, Job, MapView, cave_story, choose_layouts, choose_tasks,
            compare_generated, native_batch, read_image_origin, read_map, refresh_maps,
            start_export, start_surface, start_vanilla, story_batch, surface_roads, surface_sites,
            surface_story, surface_world_batch, terrain, terrain_batch, vanilla_room_batch,
        },
        remote::RemoteHost,
        run_cli,
        settings::{
            Catalog, Configuration, Room, RoomStore, build_bundle, build_template, fleet_room,
            generate_components, generate_modutil, parse_component, parse_lua_literal,
            parse_lua_return_table, parse_modutil, preset, preset_names, render_lua_literal,
            room_name, room_numbers, room_schedule, template_names, verify_bundle,
        },
    };
}

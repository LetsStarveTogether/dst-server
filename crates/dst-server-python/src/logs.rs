//! Python handles retain native reader ownership across cancelled Python tasks.

use std::{path::PathBuf, sync::Arc, time::Duration};

use dst_server::logs as native;
use pyo3::{
    exceptions::{PyRuntimeError, PyValueError},
    prelude::*,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, watch};

use crate::{PyJson, bounded_int, deserialize_py, from_python, register_module};

pyo3::create_exception!(_native, LogProcessError, PyRuntimeError);
pyo3::create_exception!(_native, JournalCursorError, PyRuntimeError);

pub(crate) fn error(error: anyhow::Error) -> PyErr {
    Python::attach(|py| {
        if let Some(process) = error.downcast_ref::<native::LogProcessError>() {
            let result = LogProcessError::new_err(process.to_string());
            let value = result.value(py);
            let _ = value.setattr("returncode", process.returncode);
            let _ = value.setattr("diagnostics", &process.diagnostics);
            let _ = value.setattr("diagnostics_truncated", process.diagnostics_truncated);
            let _ = value.setattr(
                "command",
                process
                    .command
                    .iter()
                    .map(|part| part.to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
            );
            result
        } else if let Some(cursor) = error.downcast_ref::<native::JournalCursorError>() {
            let result = JournalCursorError::new_err(cursor.to_string());
            let _ = result.value(py).setattr("cursor", &cursor.cursor);
            result
        } else {
            crate::anyhow_error(error)
        }
    })
}

fn positive_count(value: &Bound<'_, PyAny>) -> PyResult<usize> {
    bounded_int(
        value,
        1,
        usize::MAX as u64,
        "log reader limits must be positive integers",
    )
}

fn deadline(value: &Bound<'_, PyAny>) -> PyResult<Duration> {
    let value = from_python(value)?
        .as_f64()
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| {
            PyValueError::new_err("log completion timeout must be positive and finite")
        })?;
    Duration::try_from_secs_f64(value)
        .map_err(|_| PyValueError::new_err("log completion timeout is too large"))
}

pub(crate) fn journal_query(value: &Bound<'_, PyAny>) -> PyResult<native::JournalQuery> {
    native::JournalQuery::from_value(from_python(value)?).map_err(error)
}

fn journal_record(record: &native::JournalRecord) -> Value {
    json!({
        "fields": record.fields,
        "cursor": record.cursor(),
        "timestamp_us": record.timestamp_us(),
        "unit": record.unit(),
        "message": record.message(),
    })
}

pub(crate) fn journal_result(result: &native::JournalResult) -> Value {
    json!({
        "records": result.records.iter().map(journal_record).collect::<Vec<_>>(),
        "next_cursor": result.next_cursor,
        "has_more": result.has_more,
        "diagnostics": result.diagnostics,
        "diagnostics_truncated": result.diagnostics_truncated,
    })
}

#[pyclass(name = "JournalLogs", module = "dst_server._native")]
struct JournalLogs {
    inner: Arc<native::JournalLogs>,
    user: bool,
}

#[pymethods]
impl JournalLogs {
    #[new]
    #[pyo3(signature = (executable, max_record_bytes, max_output_bytes, user=false))]
    fn new(
        executable: PathBuf,
        #[pyo3(from_py_with = positive_count)] max_record_bytes: usize,
        #[pyo3(from_py_with = positive_count)] max_output_bytes: usize,
        user: bool,
    ) -> Self {
        Self {
            inner: Arc::new(native::JournalLogs {
                executable,
                max_record_bytes,
                max_output_bytes,
            }),
            user,
        }
    }

    #[pyo3(signature = (units, request, completion_timeout))]
    fn query<'py>(
        &self,
        py: Python<'py>,
        units: Option<Vec<String>>,
        request: &Bound<'_, PyAny>,
        #[pyo3(from_py_with = deadline)] completion_timeout: Duration,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = journal_query(request)?;
        let reader = self.inner.clone();
        let user = self.user;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let result = reader
                .query(
                    Some(native::JournalUnits::for_manager(user, units.as_deref())),
                    &request,
                    completion_timeout,
                )
                .await
                .map_err(error)?;
            Ok(PyJson(journal_result(&result)))
        })
    }

    #[pyo3(signature = (units, request))]
    fn follow<'py>(
        &self,
        py: Python<'py>,
        units: Option<Vec<String>>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = journal_query(request)?;
        let reader = self.inner.clone();
        let user = self.user;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let stream = reader
                .follow(
                    Some(native::JournalUnits::for_manager(user, units.as_deref())),
                    &request,
                )
                .await
                .map_err(error)?;
            Ok(JournalStream::from_native(stream))
        })
    }
}

#[pyclass(name = "JournalStream", module = "dst_server._native")]
pub(crate) struct JournalStream {
    inner: Arc<Mutex<native::JournalStream>>,
    diagnostics: native::JournalDiagnostics,
    pid: u32,
    closing: watch::Sender<bool>,
}

impl JournalStream {
    pub(crate) fn from_native(stream: native::JournalStream) -> Self {
        let diagnostics = stream.diagnostics_handle();
        let pid = stream.pid();
        let (closing, _) = watch::channel(false);
        Self {
            inner: Arc::new(Mutex::new(stream)),
            diagnostics,
            pid,
            closing,
        }
    }

    fn close_guard(&self) -> CloseOnCancel {
        CloseOnCancel {
            inner: self.inner.clone(),
            closing: self.closing.clone(),
            armed: true,
        }
    }
}

// A cancelled Python await must not strand a native reader behind its mutex.
struct CloseOnCancel {
    inner: Arc<Mutex<native::JournalStream>>,
    closing: watch::Sender<bool>,
    armed: bool,
}

impl CloseOnCancel {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CloseOnCancel {
    fn drop(&mut self) {
        if self.armed {
            self.closing.send_replace(true);
            let stream = self.inner.clone();
            pyo3_async_runtimes::tokio::get_runtime().spawn(async move {
                let _ = stream.lock().await.close().await;
            });
        }
    }
}

impl Drop for JournalStream {
    fn drop(&mut self) {
        self.closing.send_replace(true);
    }
}

#[pymethods]
impl JournalStream {
    #[getter]
    fn pid(&self) -> u32 {
        self.pid
    }
    #[getter]
    fn diagnostics(&self) -> String {
        self.diagnostics.snapshot().0
    }
    #[getter]
    fn diagnostics_truncated(&self) -> bool {
        self.diagnostics.snapshot().1
    }

    fn next<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let mut cleanup = self.close_guard();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let mut closing = cleanup.closing.subscribe();
            let mut stream = cleanup.inner.lock().await;
            let record = if *closing.borrow_and_update() {
                stream.close().await.map_err(error)?;
                None
            } else {
                tokio::select! {
                    biased;
                    _ = closing.changed() => { stream.close().await.map_err(error)?; None },
                    record = stream.next_record() => record.map_err(error)?,
                }
            };
            drop(stream);
            cleanup.disarm();
            Ok(PyJson(
                record.as_ref().map(journal_record).unwrap_or(Value::Null),
            ))
        })
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.closing.send_replace(true);
        let mut cleanup = self.close_guard();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            cleanup.inner.lock().await.close().await.map_err(error)?;
            cleanup.disarm();
            Ok(())
        })
    }
}

#[pyclass(name = "NetdataLogs", module = "dst_server._native")]
struct NetdataLogs {
    inner: Arc<native::NetdataLogs>,
}

#[pymethods]
impl NetdataLogs {
    #[new]
    fn new(
        executable: PathBuf,
        stock_config: PathBuf,
        config: PathBuf,
        #[pyo3(from_py_with = positive_count)] max_concurrency: usize,
        #[pyo3(from_py_with = positive_count)] max_record_bytes: usize,
        #[pyo3(from_py_with = positive_count)] max_output_bytes: usize,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: Arc::new(
                native::NetdataLogs::new(
                    executable,
                    stock_config,
                    config,
                    max_concurrency,
                    max_record_bytes,
                    max_output_bytes,
                )
                .map_err(error)?,
            ),
        })
    }

    fn search<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'_, PyAny>,
        #[pyo3(from_py_with = deadline)] timeout: Duration,
    ) -> PyResult<Bound<'py, PyAny>> {
        let search: native::history::TelemetrySearch = deserialize_py(request)?;
        let reader = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let result = search.read(&reader, timeout).await.map_err(error)?;
            Ok(PyJson(json!(result)))
        })
    }

    fn query<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'_, PyAny>,
        #[pyo3(from_py_with = deadline)] completion_timeout: Duration,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request: native::NetdataLogQuery = deserialize_py(request)?;
        request.validate().map_err(error)?;
        let reader = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let result = reader
                .query(&request, completion_timeout)
                .await
                .map_err(error)?;
            let mut value = serde_json::to_value(&result)
                .map_err(|error| PyValueError::new_err(error.to_string()))?;
            value["truncated"] = json!(result.truncated());
            value["file_status"] = json!(result.file_status());
            Ok(PyJson(value))
        })
    }
}

fn event_filter(value: &Bound<'_, PyAny>) -> PyResult<native::history::EventFilter> {
    let filter: native::history::EventFilter = deserialize_py(value)?;
    filter
        .validate(false)
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok(filter)
}

#[pyfunction]
fn normalize_event_filter(value: &Bound<'_, PyAny>) -> PyResult<PyJson> {
    Ok(PyJson(json!(event_filter(value)?)))
}

#[pyfunction]
fn decode_room_message(
    message: &Bound<'_, PyAny>,
    unit: &str,
    user: bool,
    uid: Option<&str>,
) -> PyResult<Option<PyJson>> {
    if native::history::room_writer(unit, uid, user).is_none() {
        return Ok(None);
    }
    // Intentionally bypasses `from_python`'s 65,536-node cap for binary MESSAGE arrays (up to 4 MiB).
    let field = if let Ok(bytes) = message.cast::<pyo3::types::PyList>() {
        Value::Array(
            bytes
                .iter()
                .map(|b| from_python(&b))
                .collect::<PyResult<_>>()?,
        )
    } else {
        from_python(message)?
    };
    let result = native::history::decode_journal_field(Some(&field), &Default::default(), false)
        .map_err(|reason| {
            PyValueError::new_err(format!("invalid structured room log ({reason:?})"))
        })?;
    Ok(Some(PyJson(json!(result))))
}

#[pyfunction]
fn decode_live_batch(
    records: &Bound<'_, pyo3::types::PyList>,
    filter: &Bound<'_, PyAny>,
    stream: &str,
) -> PyResult<PyJson> {
    let filter = event_filter(filter)?;
    let lifecycle = match stream {
        "lifecycle" => true,
        "events" => false,
        _ => {
            return Err(PyValueError::new_err(
                "history requires an events or lifecycle stream",
            ));
        }
    };
    let mut observations = Vec::new();
    let mut observation_indices = Vec::new();
    let mut auxiliary = Vec::new();
    let mut auxiliary_indices = Vec::new();
    let mut rejections = Vec::new();
    for (index, record) in records.iter().enumerate() {
        let result = from_python(&record)
            .map_err(|_| native::history::Rejection::InvalidEnvelope)
            .and_then(|log| {
                if native::history::live_auxiliary(&log, lifecycle)? {
                    auxiliary.push(log);
                    auxiliary_indices.push(index);
                    Ok(None)
                } else {
                    native::history::decode_record(log, &filter, false)
                }
            });
        match result {
            Ok(Some(obs)) => {
                observations.push(obs);
                observation_indices.push(index);
            }
            Ok(None) => (),
            Err(reason) => rejections.push(json!({"index": index, "reason": reason})),
        }
    }
    Ok(PyJson(json!({
        "observations": observations,
        "observation_indices": observation_indices,
        "rejections": rejections,
        "auxiliary": auxiliary,
        "auxiliary_indices": auxiliary_indices,
    })))
}

#[pyfunction]
fn event_userid_fields(name: &str) -> Vec<&'static str> {
    dst_server::events::types::participant_fields(name).to_vec()
}

pub(crate) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    register_module! {
        module;
        classes: [JournalLogs, JournalStream, NetdataLogs];
        functions: [
            normalize_event_filter,
            decode_room_message,
            decode_live_batch,
            event_userid_fields,
        ];
        exceptions: [LogProcessError, JournalCursorError];
    }
}

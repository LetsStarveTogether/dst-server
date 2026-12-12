//! Python handles retain native reader ownership across cancelled Python tasks.

use std::{future::pending, path::PathBuf, sync::Arc, time::Duration};

use dst_server::{history, logs as native};
use pyo3::prelude::*;
use pyo3_async_runtimes::tokio::future_into_py;
use serde_json::Value;
use tokio::sync::{Mutex, watch};

use crate::{PyJson, bounded_int, deserialize_py, from_python, read_json_fields};

pyo3::create_exception!(_native, LogProcessError, crate::DstError);
pyo3::create_exception!(_native, JournalCursorError, crate::DstError);

pub(crate) fn error(error: anyhow::Error) -> PyErr {
    Python::attach(|py| {
        let result = if let Some(process) = error.downcast_ref::<native::LogProcessError>() {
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
            let result = JournalCursorError::new_err(error.to_string());
            let _ = result.value(py).setattr("cursor", &cursor.cursor);
            result
        } else {
            return crate::anyhow_error(error);
        };
        let failure = dst_server::Error::from(error);
        let value = result.value(py);
        let _ = value.setattr("code", PyJson(serde_json::json!(failure.code)));
        let _ = value.setattr("details", PyJson(failure.details()));
        let _ = value.setattr("message", failure.message);
        result
    })
}

fn invalid_input(error: PyErr) -> PyErr {
    crate::py_error(dst_server::Error::invalid("logs", error.to_string()))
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
    Ok(crate::positive_duration(Some(value), "timeout")?.expect("required timeout"))
}

pub(crate) fn journal_query(value: &Bound<'_, PyAny>) -> PyResult<native::JournalQuery> {
    native::JournalQuery::from_value(from_python(value).map_err(invalid_input)?)
        .map_err(crate::py_error)
}

fn journal_record(record: native::JournalRecord) -> Value {
    Value::from_iter([
        ("cursor", record.cursor().into()),
        ("timestamp_us", record.timestamp_us().into()),
        ("unit", record.unit().into()),
        ("message", record.message().into()),
        ("fields", Value::Object(record.fields)),
    ])
}

pub(crate) fn journal_result(result: native::JournalResult) -> PyJson {
    let records = result.records.into_iter().map(journal_record).collect();
    PyJson(Value::from_iter([
        ("records", Value::Array(records)),
        ("next_cursor", result.next_cursor.into()),
        ("has_more", result.has_more.into()),
        ("diagnostics", result.diagnostics.into()),
        ("diagnostics_truncated", result.diagnostics_truncated.into()),
    ]))
}

#[pyclass(module = "dst_server._native")]
pub(super) struct JournalLogs {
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
                timeout: native::DEFAULT_TIMEOUT,
                max_record_bytes,
                max_output_bytes,
            }),
            user,
        }
    }

    #[pyo3(signature = (units, request, timeout))]
    fn query<'py>(
        &self,
        py: Python<'py>,
        units: Option<Vec<String>>,
        request: &Bound<'_, PyAny>,
        #[pyo3(from_py_with = deadline)] timeout: Duration,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = journal_query(request)?;
        let reader = self.inner.clone();
        let user = self.user;
        future_into_py(py, async move {
            reader
                .query_cancellable(
                    Some(native::JournalUnits::for_manager(user, units.as_deref())),
                    &request,
                    timeout,
                    pending(),
                )
                .await
                .map(journal_result)
                .map_err(error)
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
        future_into_py(py, async move {
            let stream = reader
                .follow(
                    Some(native::JournalUnits::for_manager(user, units.as_deref())),
                    &request,
                )
                .await
                .map_err(crate::py_error)?;
            Ok(JournalStream::from_native(stream))
        })
    }
}

#[pyclass(module = "dst_server._native")]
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
        future_into_py(py, async move {
            let mut closing = cleanup.closing.subscribe();
            let mut stream = cleanup.inner.lock().await;
            let record = if *closing.borrow_and_update() {
                stream.close_raw().await.map_err(error)?;
                None
            } else {
                tokio::select! {
                    biased;
                    _ = closing.changed() => { stream.close_raw().await.map_err(error)?; None },
                    record = stream.next_raw() => record.map_err(error)?,
                }
            };
            drop(stream);
            cleanup.disarm();
            Ok(PyJson(Value::from(record.map(journal_record))))
        })
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.closing.send_replace(true);
        let mut cleanup = self.close_guard();
        future_into_py(py, async move {
            cleanup
                .inner
                .lock()
                .await
                .close_raw()
                .await
                .map_err(error)?;
            cleanup.disarm();
            Ok(())
        })
    }
}

#[pyclass(module = "dst_server._native")]
pub(super) struct NetdataLogs {
    inner: Arc<native::NetdataLogs>,
}

#[pymethods]
impl NetdataLogs {
    #[new]
    fn new(
        executable: PathBuf,
        stock_config: PathBuf,
        config: PathBuf,
        #[pyo3(from_py_with = positive_count)] concurrency: usize,
        #[pyo3(from_py_with = positive_count)] max_record_bytes: usize,
        #[pyo3(from_py_with = positive_count)] max_output_bytes: usize,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: Arc::new(
                native::NetdataLogs::new(
                    executable,
                    stock_config,
                    config,
                    concurrency,
                    max_record_bytes,
                    max_output_bytes,
                )
                .map_err(crate::py_error)?,
            ),
        })
    }

    fn search<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'_, PyAny>,
        #[pyo3(from_py_with = deadline)] timeout: Duration,
    ) -> PyResult<Bound<'py, PyAny>> {
        let search: history::TelemetrySearch = deserialize_py(request).map_err(invalid_input)?;
        let reader = self.inner.clone();
        future_into_py(py, async move {
            let result = search
                .read_cancellable(&reader, timeout, pending())
                .await
                .map_err(error)?;
            PyJson::serialize(result)
        })
    }

    fn query<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'_, PyAny>,
        #[pyo3(from_py_with = deadline)] timeout: Duration,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request: native::NetdataLogQuery = deserialize_py(request).map_err(invalid_input)?;
        let reader = self.inner.clone();
        future_into_py(py, async move {
            let result = reader
                .query_cancellable(&request, timeout, pending())
                .await
                .map_err(error)?;
            PyJson::serialize(result)
        })
    }
}

pub(super) fn event_filter(value: &Bound<'_, PyAny>) -> PyResult<history::EventFilter> {
    let filter: history::EventFilter = deserialize_py(value).map_err(invalid_input)?;
    filter.validate(false).map_err(crate::py_error)?;
    Ok(filter)
}

#[pyfunction]
pub(super) fn normalize_event_filter(value: &Bound<'_, PyAny>) -> PyResult<PyJson> {
    PyJson::serialize(event_filter(value)?)
}

#[pyfunction]
pub(super) fn decode_room_message(
    message: &Bound<'_, PyAny>,
    unit: &str,
    user: bool,
    uid: Option<&str>,
) -> PyResult<Option<PyJson>> {
    if history::room_writer(unit, uid, user).is_none() {
        return Ok(None);
    }
    // Repeated MESSAGE fields share one budget, including a node per binary byte.
    let field = read_json_fields(
        message,
        0,
        &mut 0,
        native::RECORD_BYTES + 1,
        crate::JsonInput::Plain,
    )?;
    let result = history::decode_journal_field(Some(&field), &Default::default(), false).map_err(
        |reason| {
            crate::py_error(dst_server::Error::invalid(
                "message",
                format!("invalid structured room log ({reason:?})"),
            ))
        },
    )?;
    result.map(PyJson::serialize).transpose()
}

pub(super) fn live_batch(
    batch: dst_server::runtime::rpc::Batch,
    filter: &history::EventFilter,
    stream: dst_server::runtime::rpc::StreamKind,
) -> PyResult<PyJson> {
    PyJson::serialize(
        history::LiveHistoryBatch::decode(batch, stream, filter).map_err(crate::py_error)?,
    )
}

#[pyfunction]
pub(super) fn reconcile_history(
    records: Vec<Bound<'_, PyAny>>,
    projections: Vec<(Bound<'_, PyAny>, Bound<'_, PyAny>)>,
) -> PyResult<bool> {
    let complete = records
        .iter()
        .map(from_python)
        .collect::<PyResult<Vec<_>>>()
        .map_err(invalid_input)?;
    let projections = projections
        .iter()
        .map(|(source, hit)| Ok((deserialize_py(source)?, deserialize_py(hit)?)))
        .collect::<PyResult<Vec<_>>>()
        .map_err(invalid_input)?;
    Ok(history::records_conflict(
        complete,
        projections.iter().map(|(source, hit)| (source, hit)),
    ))
}

#[pyfunction]
pub(super) fn event_userid_fields(name: &str) -> Vec<&'static str> {
    dst_server::events::types::participant_fields(name).to_vec()
}

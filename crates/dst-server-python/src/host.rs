//! Async Python access to the shared native host API.

use std::{
    num::NonZeroUsize,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use dst_server::{
    LocalHost, management::default_quadlet_dir, rooms, runtime::deployment::validate_port_pool,
    runtime::host as native,
};
use pyo3::{
    prelude::*,
    types::{PyCFunction, PyMapping},
};
use pyo3_async_runtimes::tokio::future_into_py;
use tokio::sync::{Notify, OnceCell};

use crate::{
    Client, JsonInput, PyJson, anyhow_error as error, archive, bounded_int, deserialize_py,
    duration, logs, positive_duration, py_error,
    settings::{Configuration, Room, RoomStore},
};

pub(crate) fn room_number(value: &Bound<'_, PyAny>) -> PyResult<u16> {
    bounded_int(
        value,
        0,
        u64::from(rooms::MAX_ROOM_SLOT),
        "room number must be an integer from 0 through 299",
    )
}

fn room_numbers(value: &Bound<'_, PyAny>) -> PyResult<Vec<u16>> {
    value
        .extract::<Vec<Bound<'_, PyAny>>>()?
        .iter()
        .map(room_number)
        .collect()
}

type WireOutcome<T> = (u16, PyJson, Option<bool>, Option<T>, Option<PyJson>);

// Local readback must retain credentials inside a native Room until explicitly saved.
pub(super) fn outcomes<T, U>(
    rows: Vec<native::RoomOutcome<T>>,
    convert: impl Fn(T) -> PyResult<U>,
) -> PyResult<Vec<WireOutcome<U>>> {
    rows.into_iter()
        .map(|row| {
            let (value, failure) = match row.result {
                Ok(value) => (Some(convert(value)?), None),
                Err(error) => (None, Some(PyJson::serialize(error)?)),
            };
            Ok((
                row.number,
                PyJson::serialize(row.state)?,
                row.submitted,
                value,
                failure,
            ))
        })
        .collect()
}

fn batch_options(
    concurrency: Option<usize>,
    stop_on_error: Option<bool>,
    timeout: Option<&Bound<'_, PyAny>>,
) -> PyResult<native::BatchOptions> {
    Ok(native::BatchOptions {
        concurrency,
        stop_on_error,
        timeout: duration(timeout, "timeout")?,
    })
}

#[pyclass(module = "dst_server._native", name = "_OperationSnapshot", frozen)]
pub(super) struct OperationSnapshot {
    pub(super) request: Arc<native::HostOperation>,
    reload: Arc<OnceCell<dst_server::Result<()>>>,
    submitted: AtomicBool,
}

impl OperationSnapshot {
    pub(super) fn completed(&self, reply: native::HostReply) -> PyResult<PyJson> {
        self.submitted.store(true, Ordering::Release);
        PyJson::serialize(reply)
    }
}

#[pymethods]
impl OperationSnapshot {
    /// The request and reload belong to one node in this batch. Each room has its own receipt.
    fn tracked(&self) -> Self {
        Self {
            request: self.request.clone(),
            reload: self.reload.clone(),
            submitted: AtomicBool::new(false),
        }
    }

    #[getter]
    fn submitted(&self) -> bool {
        self.submitted.load(Ordering::Acquire)
    }

    #[getter]
    fn mutating(&self) -> bool {
        self.request.mutating()
    }

    #[staticmethod]
    fn batch_options(
        mutating: bool,
        concurrency: Option<usize>,
        stop_on_error: Option<bool>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<(NonZeroUsize, bool)> {
        batch_options(concurrency, stop_on_error, timeout)?
            .resolve(mutating)
            .map_err(py_error)
    }
}

#[pyfunction]
pub(super) fn _snapshot(value: &Bound<'_, PyMapping>, remote: bool) -> PyResult<OperationSnapshot> {
    let request: native::HostOperation =
        JsonInput::Model("HostOperation").deserialize(value.as_any())?;
    if remote {
        request.validate_remote()
    } else {
        request.validate()
    }
    .map_err(error)?;
    Ok(OperationSnapshot {
        request: Arc::new(request),
        reload: Arc::default(),
        submitted: AtomicBool::new(false),
    })
}

#[pyclass(module = "dst_server._native")]
pub(crate) struct Host {
    pub(crate) inner: Arc<native::Host>,
}

#[pymethods]
impl Host {
    #[new]
    #[pyo3(signature = (root, quadlet_dir=None, *, systemctl=None, journalctl=None, user=false, command_timeout=None, log_timeout=None, port_start=None, port_end=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        root: PathBuf,
        quadlet_dir: Option<PathBuf>,
        systemctl: Option<PathBuf>,
        journalctl: Option<PathBuf>,
        user: bool,
        command_timeout: Option<&Bound<'_, PyAny>>,
        log_timeout: Option<&Bound<'_, PyAny>>,
        port_start: Option<&Bound<'_, PyAny>>,
        port_end: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let quadlet_dir = match quadlet_dir {
            Some(path) => path,
            None => default_quadlet_dir(user).map_err(py_error)?,
        };
        let mut host = native::Host::new(root, quadlet_dir);
        host.systemd.user = user;
        let port =
            |value: &Bound<'_, PyAny>| bounded_int(value, 1, 65535, "expected a valid UDP port");
        let start = port_start
            .map(port)
            .transpose()?
            .unwrap_or(*host.port_pool.start());
        let end = port_end
            .map(port)
            .transpose()?
            .unwrap_or(*host.port_pool.end());
        let port_pool = start..=end;
        validate_port_pool(&port_pool).map_err(error)?;
        if let Some(timeout) = positive_duration(command_timeout, "command_timeout")? {
            host.systemd.command_timeout = timeout;
        }
        if let Some(timeout) = positive_duration(log_timeout, "log_timeout")? {
            host.journals.timeout = timeout;
        }
        if let Some(executable) = systemctl {
            host.systemd.executable = executable;
        }
        if let Some(executable) = journalctl {
            host.journals.executable = executable;
        }
        host.port_pool = port_pool;
        Ok(Self {
            inner: Arc::new(host),
        })
    }

    #[getter]
    fn user(&self) -> bool {
        self.inner.systemd.user
    }

    #[getter]
    fn rooms(&self) -> RoomStore {
        RoomStore {
            inner: self.inner.rooms.clone(),
        }
    }

    fn is_managed(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = room_number)] number: u16,
    ) -> PyResult<bool> {
        py.detach(|| self.inner.is_managed(number)).map_err(error)
    }

    fn units(&self, #[pyo3(from_py_with = room_number)] number: u16) -> PyResult<Vec<String>> {
        self.inner.units(number).map_err(error)
    }

    fn load<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            let inner = host.load(number).await.map_err(error)?;
            Ok(Room { inner })
        })
    }

    #[pyo3(signature = (number, *, require_stopped=false, client_compatible=false, compression_level=None))]
    fn export<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
        require_stopped: bool,
        client_compatible: bool,
        compression_level: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = dst_server::management::ExportOptions {
            require_stopped,
            client_compatible,
            compression_level: archive::parse_compression_level(compression_level)?,
        };
        let host = self.inner.clone();
        future_into_py(py, async move {
            let archive = host.export(number, options).await.map_err(error)?;
            Python::attach(|py| archive::ClusterArchive::from_native(py, archive))
        })
    }

    fn create<'py>(&self, py: Python<'py>, definition: Py<Room>) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            let inner = host.create(&definition.get().inner).await.map_err(error)?;
            Ok(Room { inner })
        })
    }

    fn replace_config<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
        source: &Configuration,
    ) -> PyResult<Bound<'py, PyAny>> {
        let config = source.cluster()?;
        let host = LocalHost::from(self.inner.clone());
        future_into_py(py, async move {
            let config = host
                .replace_config(number, config)
                .await
                .map_err(py_error)?;
            Python::attach(|py| Configuration::from_config(&config).into_python(py))
        })
    }

    fn patch_config<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
        settings: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let settings = JsonInput::Model("ClusterSettings").deserialize(settings)?;
        let host = LocalHost::from(self.inner.clone());
        future_into_py(py, async move {
            host.patch_config(number, &settings).await.map_err(py_error)
        })
    }

    fn operate<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
        snapshot: Py<OperationSnapshot>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            let row = snapshot.get();
            row.completed(
                host.operate_tracked(number, &row.request, &row.reload, &row.submitted)
                    .await
                    .map_err(error)?,
            )
        })
    }

    fn provision<'py>(
        &self,
        py: Python<'py>,
        definitions: Vec<PyRef<'_, Room>>,
        concurrency: usize,
        stop_on_error: bool,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyCFunction>)> {
        let definitions: Vec<rooms::Room> =
            definitions.iter().map(|room| room.inner.clone()).collect();
        let options = batch_options(Some(concurrency), Some(stop_on_error), timeout)?;
        let cancel = Arc::new(Notify::new());
        let cancelled = cancel.clone().notified_owned();
        let stop = PyCFunction::new_closure(py, None, None, move |_, _| cancel.notify_one())?;
        let host = self.inner.clone();
        let result = future_into_py(py, async move {
            let rows = host
                .provision_cancellable(&definitions, options, cancelled)
                .await
                .map_err(error)?;
            outcomes(rows, |inner| Ok(Room { inner }))
        })?;
        Ok((result, stop))
    }

    fn list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            outcomes(host.list().await.map_err(error)?, PyJson::serialize)
        })
    }

    fn connect<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            let inner = host.connect(number).await.map_err(error)?;
            Ok(Client { inner })
        })
    }

    #[pyo3(signature = (request, timeout=None))]
    fn history_page<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'_, PyAny>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let query = deserialize_py(request)?;
        let host = self.inner.clone();
        let timeout = positive_duration(timeout, "timeout")?.unwrap_or(host.journals.timeout);
        future_into_py(py, async move {
            let page = host
                .history_page_with(query, timeout)
                .await
                .map_err(logs::error)?;
            PyJson::serialize(page)
        })
    }

    #[pyo3(signature = (numbers, request, timeout=None))]
    fn journal<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_numbers)] numbers: Vec<u16>,
        request: &Bound<'_, PyAny>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = logs::journal_query(request)?;
        let host = self.inner.clone();
        let timeout = positive_duration(timeout, "timeout")?.unwrap_or(host.journals.timeout);
        future_into_py(py, async move {
            host.journal_with(&numbers, &request, timeout)
                .await
                .map(logs::journal_result)
                .map_err(logs::error)
        })
    }

    fn follow_journal<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_numbers)] numbers: Vec<u16>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = logs::journal_query(request)?;
        let host = self.inner.clone();
        future_into_py(py, async move {
            let stream = host
                .follow_journal(&numbers, &request)
                .await
                .map_err(logs::error)?;
            Ok(logs::JournalStream::from_native(stream))
        })
    }
}

//! Async Python access to the shared native host API.

use std::{path::PathBuf, sync::Arc};

use dst_server::{
    deployment::validate_port_pool,
    host as native,
    host_operations::{self, HostOperation},
    rooms,
};
use pyo3::{exceptions::PyValueError, prelude::*};
use serde_json::Value;

use crate::{
    Client, PyJson, anyhow_error as error, bounded_int, deserialize_py, logs, register_module,
    settings::{Room, RoomStore},
};

fn operation(value: &Bound<'_, PyAny>) -> PyResult<HostOperation> {
    let operation: HostOperation = deserialize_py(value)?;
    operation.validate().map_err(error)?;
    Ok(operation)
}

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

#[pyclass(name = "Host", module = "dst_server._native")]
pub(crate) struct Host {
    pub(crate) inner: Arc<native::Host>,
}

#[pymethods]
impl Host {
    #[new]
    #[pyo3(signature = (root, quadlet_dir, *, systemctl=None, journalctl=None, user=false, command_timeout=30.0, port_start=30000, port_end=65535))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        root: PathBuf,
        quadlet_dir: PathBuf,
        systemctl: Option<PathBuf>,
        journalctl: Option<PathBuf>,
        user: bool,
        command_timeout: f64,
        port_start: u16,
        port_end: u16,
    ) -> PyResult<Self> {
        let port_pool = port_start..=port_end;
        validate_port_pool(&port_pool).map_err(|error| PyValueError::new_err(error.to_string()))?;
        let mut host = native::Host::new(root, quadlet_dir);
        host.systemd.user = user;
        host.systemd.command_timeout = host_operations::duration(command_timeout).map_err(error)?;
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
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let inner = host.load(number).await.map_err(error)?;
            Ok(Room { inner })
        })
    }

    fn create<'py>(
        &self,
        py: Python<'py>,
        definition: PyRef<'_, Room>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        let definition = definition.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let inner = host.create(&definition).await.map_err(error)?;
            Ok(Room { inner })
        })
    }

    fn edit<'py>(
        &self,
        py: Python<'py>,
        definition: PyRef<'_, Room>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        let definition = definition.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let inner = host.edit(&definition).await.map_err(error)?;
            Ok(Room { inner })
        })
    }

    fn edit_fields<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
        changes: &Bound<'_, PyAny>,
        unset: Vec<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let changes: Vec<(String, Value)> = deserialize_py(changes)?;
        let host = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let inner = host
                .edit_fields(number, &changes, &unset)
                .await
                .map_err(error)?;
            Ok(Room { inner })
        })
    }

    fn operate<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = operation(request)?;
        let host = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            host.operate(number, &request)
                .await
                .map(PyJson)
                .map_err(error)
        })
    }

    fn batch<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_numbers)] numbers: Vec<u16>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = operation(request)?;
        let host = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let result = host.batch(&numbers, &request).await.map_err(error)?;
            Ok(PyJson(Value::Array(result)))
        })
    }

    fn provision<'py>(
        &self,
        py: Python<'py>,
        definitions: Vec<PyRef<'_, Room>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let definitions: Vec<rooms::Room> =
            definitions.iter().map(|room| room.inner.clone()).collect();
        let host = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let result = host.provision(&definitions).await.map_err(error)?;
            Ok(PyJson(Value::Array(result)))
        })
    }

    fn list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let result = host.list().await.map_err(error)?;
            Ok(PyJson(Value::Array(result)))
        })
    }

    fn connect<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let inner = host.connect(number).await.map_err(error)?;
            Ok(Client { inner })
        })
    }

    fn history_page<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut query: dst_server::logs::history::HistoryQuery = deserialize_py(request)?;
        let host = self.inner.clone();
        query.selection.user = host.systemd.user;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let page = query
                .read(
                    &host.journals,
                    std::time::Duration::from_secs(30),
                    std::future::pending(),
                )
                .await
                .map_err(logs::error)?;
            PyJson::serialize(page)
        })
    }

    fn journal<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_numbers)] numbers: Vec<u16>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = logs::journal_query(request)?;
        let host = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let result = host
                .journal(&numbers, &request)
                .await
                .map_err(logs::error)?;
            Ok(PyJson(logs::journal_result(&result)))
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
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let stream = host
                .follow_journal(&numbers, &request)
                .await
                .map_err(logs::error)?;
            Ok(logs::JournalStream::from_native(stream))
        })
    }
}

pub(crate) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    register_module! {
        module;
        classes: [Host];
    }
}

//! Async Python access to the shared native host API.

use std::{path::PathBuf, sync::Arc};

use dst_server::{deployment::validate_port_pool, host as native, model::positive_duration, rooms};
use pyo3::{exceptions::PyValueError, prelude::*, types::PyMapping};
use pyo3_async_runtimes::tokio::future_into_py;
use serde_json::Value;

use crate::{
    Client, JsonInput, PyJson, anyhow_error as error, archive, bounded_int, deserialize_py, logs,
    py_error,
    settings::{Room, RoomStore},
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

#[pyclass(module = "dst_server._native", name = "_OperationSnapshot", frozen)]
pub(super) struct OperationSnapshot(Arc<native::HostOperation>);

#[pyfunction]
pub(super) fn _snapshot(value: &Bound<'_, PyMapping>, remote: bool) -> PyResult<OperationSnapshot> {
    let request = local_operation(value.as_any())?;
    if remote {
        request.validate_remote()
    } else {
        request.validate()
    }
    .map_err(error)?;
    Ok(OperationSnapshot(request))
}

fn local_operation(value: &Bound<'_, PyAny>) -> PyResult<Arc<native::HostOperation>> {
    operation(value, |error| PyValueError::new_err(error.to_string()))
}

pub(super) fn operation(
    value: &Bound<'_, PyAny>,
    invalid: impl FnOnce(serde_json::Error) -> PyErr,
) -> PyResult<Arc<native::HostOperation>> {
    if let Ok(snapshot) = value.cast::<OperationSnapshot>() {
        return Ok(snapshot.get().0.clone());
    }
    let request = JsonInput::Model("HostOperation").read(value)?;
    serde_json::from_value(request)
        .map(Arc::new)
        .map_err(invalid)
}

#[pyclass(module = "dst_server._native")]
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
        host.systemd.command_timeout =
            positive_duration("timeout", command_timeout).map_err(py_error)?;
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

    #[pyo3(signature = (number, *, stopped=false, client_compatible=false, compression_level=9))]
    fn export<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
        stopped: bool,
        client_compatible: bool,
        #[pyo3(from_py_with = archive::level)] compression_level: u32,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            let archive = host
                .export(number, stopped, client_compatible, compression_level)
                .await
                .map_err(error)?;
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

    fn edit<'py>(&self, py: Python<'py>, definition: Py<Room>) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            let inner = host.edit(&definition.get().inner).await.map_err(error)?;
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
        let changes: Vec<(String, Value)> = JsonInput::Changes.deserialize(changes)?;
        let host = self.inner.clone();
        future_into_py(py, async move {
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
        #[pyo3(from_py_with = local_operation)] request: Arc<native::HostOperation>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(host.operate(number, &request).await.map_err(error)?)
        })
    }

    fn batch<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_numbers)] numbers: Vec<u16>,
        #[pyo3(from_py_with = local_operation)] request: Arc<native::HostOperation>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(host.batch(&numbers, &request).await.map_err(error)?)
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
        future_into_py(py, async move {
            PyJson::serialize(host.provision(&definitions).await.map_err(error)?)
        })
    }

    fn list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(host.list().await.map_err(error)?)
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

    fn history_page<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let query = deserialize_py(request)?;
        let host = self.inner.clone();
        future_into_py(py, async move {
            let page = host.history_page(query).await.map_err(logs::error)?;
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
        future_into_py(py, async move {
            host.journal(&numbers, &request)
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

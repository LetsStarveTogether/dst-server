//! Python access to the native remote host client.

use std::{path::PathBuf, sync::Arc};

use dst_server::{model::positive_duration, remote};
use pyo3::{exceptions::PyValueError, prelude::*};
use pyo3_async_runtimes::tokio::future_into_py;

use crate::{
    PyJson, anyhow_error,
    archive::{ClusterArchive, level},
    bounded_int, deserialize_py,
    host::{operation, room_number},
    py_error,
};

#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct RemoteHost {
    inner: Arc<remote::RemoteHost>,
}

#[pymethods]
impl RemoteHost {
    #[new]
    #[pyo3(signature = (node, host, port, *, ca, cert, key, server_name=None, timeout=1300.0))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        node: String,
        host: String,
        port: &Bound<'_, PyAny>,
        ca: PathBuf,
        cert: PathBuf,
        key: PathBuf,
        server_name: Option<String>,
        timeout: f64,
    ) -> PyResult<Self> {
        let port = bounded_int(
            port,
            1,
            u64::from(u16::MAX),
            "port must be an integer from 1 through 65535",
        )?;
        let timeout = positive_duration("timeout", timeout).map_err(py_error)?;
        let credentials = remote::Credentials { ca, cert, key };
        let inner = py
            .detach(|| {
                remote::RemoteHost::new(node, host, port, server_name, &credentials, timeout)
            })
            .map_err(anyhow_error)?;
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    #[getter]
    fn node(&self) -> &str {
        self.inner.node()
    }

    fn list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(host.list().await.map_err(py_error)?)
        })
    }

    fn operate<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = operation(request, |_| {
            PyValueError::new_err("invalid remote host operation")
        })?;
        let host = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(host.operate(number, &request).await.map_err(py_error)?)
        })
    }

    fn deploy<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(host.deploy(number).await.map_err(py_error)?)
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
            PyJson::serialize(host.history_page(query).await.map_err(py_error)?)
        })
    }

    #[pyo3(signature = (number, *, stopped=false, client_compatible=false, compression_level=9))]
    fn export<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = room_number)] number: u16,
        stopped: bool,
        client_compatible: bool,
        #[pyo3(from_py_with = level)] compression_level: u32,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = self.inner.clone();
        future_into_py(py, async move {
            let archive = host
                .export(number, stopped, client_compatible, compression_level)
                .await
                .map_err(py_error)?;
            Python::attach(|py| ClusterArchive::from_native(py, archive))
        })
    }
}

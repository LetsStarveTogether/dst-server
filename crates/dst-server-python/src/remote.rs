//! Python access to the native remote host client.

use std::{path::PathBuf, sync::Arc};

use dst_server::runtime::remote;
use pyo3::prelude::*;
use pyo3_async_runtimes::tokio::future_into_py;

use crate::{
    PyJson, anyhow_error,
    archive::{ClusterArchive, parse_compression_level},
    bounded_int, deserialize_py,
    host::{OperationSnapshot, outcomes, room_number},
    positive_duration, py_error,
};

#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct RemoteHost {
    pub(super) inner: Arc<remote::HostClient>,
}

#[pymethods]
impl RemoteHost {
    #[new]
    #[pyo3(signature = (node, host, port, *, ca, cert, key, server_name=None, connect_timeout=None, command_timeout=None))]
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
        connect_timeout: Option<&Bound<'_, PyAny>>,
        command_timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let port = bounded_int(
            port,
            1,
            u64::from(u16::MAX),
            "port must be an integer from 1 through 65535",
        )?;
        let connect = positive_duration(connect_timeout, "connect_timeout")?
            .unwrap_or(remote::DEFAULT_CONNECT_TIMEOUT);
        let command = positive_duration(command_timeout, "command_timeout")?;
        let credentials = remote::Credentials { ca, cert, key };
        let inner = py
            .detach(|| {
                remote::HostClient::new(node, host, port, server_name, &credentials, connect)
            })
            .map_err(anyhow_error)?
            .with_timeout(command)
            .map_err(py_error)?;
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
            outcomes(host.list().await.map_err(py_error)?, PyJson::serialize)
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
            row.completed(host.operate(number, &row.request).await.map_err(py_error)?)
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

    #[pyo3(signature = (request, timeout=None))]
    fn history_page<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'_, PyAny>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let query = deserialize_py(request)?;
        let host = match positive_duration(timeout, "timeout")? {
            Some(timeout) => Arc::new(self.inner.with_timeout(Some(timeout)).map_err(py_error)?),
            None => self.inner.clone(),
        };
        future_into_py(py, async move {
            PyJson::serialize(host.history_page(query).await.map_err(py_error)?)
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
            compression_level: parse_compression_level(compression_level)?,
        };
        let host = self.inner.clone();
        future_into_py(py, async move {
            let archive = host.export(number, options).await.map_err(py_error)?;
            Python::attach(|py| ClusterArchive::from_native(py, archive))
        })
    }
}

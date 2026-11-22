use dst_server::{
    Error,
    steam::{self, MAX_PUBLISHED_FILES, PublishedFileId, QueryOptions, SteamConfig},
};
use pyo3::{
    prelude::*,
    types::{PyBool, PyByteArray, PyBytes, PySequence},
};
use pyo3_async_runtimes::tokio::future_into_py;

use crate::{PyJson, duration, py_error};

#[pyclass(module = "dst_server._native")]
pub(super) struct SteamClient {
    inner: steam::SteamClient,
}

fn file_ids(ids: &Bound<'_, PyAny>) -> PyResult<Vec<PublishedFileId>> {
    let invalid = || {
        py_error(Error::invalid(
            "ids",
            "expected a sequence of unsigned 64-bit integers",
        ))
    };
    if ids.is_instance_of::<PyBytes>() || ids.is_instance_of::<PyByteArray>() {
        return Err(invalid());
    }
    let ids = ids.cast::<PySequence>().map_err(|_| invalid())?;
    ids.try_iter()?
        .take(MAX_PUBLISHED_FILES + 1)
        .map(|item| {
            let item = item?;
            if item.is_instance_of::<PyBool>() {
                return Err(invalid());
            }
            item.extract::<u64>()
                .map(PublishedFileId)
                .map_err(|_| invalid())
        })
        .collect()
}

#[pymethods]
impl SteamClient {
    #[new]
    #[pyo3(signature = (*, endpoint=None, proxy=None, timeout=None, request_timeout=None, connect_timeout=None))]
    fn new(
        endpoint: Option<String>,
        proxy: Option<String>,
        timeout: Option<&Bound<'_, PyAny>>,
        request_timeout: Option<&Bound<'_, PyAny>>,
        connect_timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let defaults = SteamConfig::default();
        let config = SteamConfig {
            endpoint: endpoint.unwrap_or(defaults.endpoint),
            proxy: proxy.map(Into::into),
            timeout: duration(timeout, "timeout")?.unwrap_or(defaults.timeout),
            request_timeout: duration(request_timeout, "request_timeout")?
                .unwrap_or(defaults.request_timeout),
            connect_timeout: duration(connect_timeout, "connect_timeout")?
                .unwrap_or(defaults.connect_timeout),
        };
        Ok(Self {
            inner: steam::SteamClient::new_with(config).map_err(py_error)?,
        })
    }

    #[pyo3(signature = (ids, *, timeout=None, request_timeout=None))]
    fn get_published_file_details<'py>(
        &self,
        py: Python<'py>,
        ids: &Bound<'_, PyAny>,
        timeout: Option<&Bound<'_, PyAny>>,
        request_timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ids = file_ids(ids)?;
        let options = QueryOptions {
            timeout: duration(timeout, "timeout")?,
            request_timeout: duration(request_timeout, "request_timeout")?,
        };
        let client = self.inner.clone();
        future_into_py(py, async move {
            let files = client
                .get_published_file_details_with(&ids, options)
                .await
                .map_err(py_error)?;
            PyJson::serialize(files)
        })
    }
}

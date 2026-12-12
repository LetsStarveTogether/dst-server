//! Native archive files with Python BinaryIO access and awaited upload cleanup.

use std::{
    collections::BTreeMap,
    io::Write,
    os::fd::AsRawFd,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use dst_server::{Error, ErrorCode, archive as native, saves};
use pyo3::{
    exceptions::{PyOSError, PyTypeError, PyValueError},
    prelude::*,
    types::PyBytes,
};
use pyo3_async_runtimes::tokio::future_into_py;

use crate::{
    JsonInput, PyJson, anyhow_error as error, bounded_int, deserialize_py,
    host::room_number,
    maps::{MapView, options},
    py_error,
    settings::{Configuration, RoomStore, config_files},
    spawn_blocking,
};

#[pyclass(module = "dst_server._native", frozen)]
pub(crate) struct Save {
    pub(crate) inner: saves::Save,
}

#[pymethods]
impl Save {
    #[staticmethod]
    fn open(py: Python<'_>, source: PathBuf) -> PyResult<Bound<'_, PyAny>> {
        future_into_py(py, async move {
            saves::Save::open(source)
                .await
                .map(|inner| Self { inner })
                .map_err(py_error)
        })
    }

    #[staticmethod]
    fn from_files(py: Python<'_>, files: BTreeMap<String, Vec<u8>>) -> PyResult<Self> {
        let files = config_files(files)?;
        let inner = py
            .detach(|| saves::Save::from_files(&files))
            .map_err(py_error)?;
        Ok(Self { inner })
    }

    fn config(&self, py: Python<'_>) -> PyResult<Configuration> {
        let config = py.detach(|| self.inner.config()).map_err(py_error)?;
        Ok(Configuration::from_config(&config))
    }

    fn has_worlds(&self, py: Python<'_>) -> PyResult<bool> {
        py.detach(|| self.inner.has_worlds()).map_err(py_error)
    }

    fn get_session(&self, py: Python<'_>, shard: &str) -> PyResult<Option<String>> {
        py.detach(|| self.inner.get_session(shard))
            .map_err(py_error)
    }

    fn list_snapshots(&self, py: Python<'_>, shard: &str) -> PyResult<PyJson> {
        let snapshots = py
            .detach(|| self.inner.list_snapshots(shard))
            .map_err(py_error)?;
        PyJson::serialize(snapshots)
    }

    #[pyo3(signature = (shard, *, snapshot=None, fields=None))]
    fn read_map<'py>(
        &self,
        py: Python<'py>,
        shard: String,
        snapshot: Option<&Bound<'_, PyAny>>,
        fields: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let snapshot = crate::maps::snapshot(snapshot)?;
        let save = self.inner.clone();
        let fields = options(fields)?;
        future_into_py(py, async move {
            save.read_map_with(&shard, snapshot, fields)
                .await
                .map(MapView::from)
                .map_err(py_error)
        })
    }

    #[pyo3(signature = (selected, *, fields=None))]
    fn read_snapshot<'py>(
        &self,
        py: Python<'py>,
        selected: &Bound<'_, PyAny>,
        fields: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let save = self.inner.clone();
        let selected = deserialize_py(selected)?;
        let fields = options(fields)?;
        future_into_py(py, async move {
            save.read_snapshot_with(&selected, fields)
                .await
                .map(MapView::from)
                .map_err(py_error)
        })
    }
}

#[pyfunction]
pub(super) fn import_archive<'py>(
    py: Python<'py>,
    source: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let source = if let Ok(archive) = source.extract::<PyRef<'_, ClusterArchive>>() {
        native::ImportSource::Archive(archive.copy()?.into_file())
    } else {
        native::ImportSource::Path(source.extract()?)
    };
    future_into_py(py, async move {
        native::import_cluster(source)
            .await
            .map(|inner| ImportedCluster {
                inner: Arc::new(inner),
            })
            .map_err(py_error)
    })
}

#[pyclass(module = "dst_server._native", frozen)]
pub(crate) struct ImportedCluster {
    pub(crate) inner: Arc<native::ImportedCluster>,
}

#[pymethods]
impl ImportedCluster {
    fn config(&self) -> Configuration {
        Configuration::from_config(&self.inner.config())
    }

    #[getter]
    fn files(&self) -> Vec<&str> {
        self.inner
            .files()
            .keys()
            .map(|path| path.to_str().unwrap())
            .collect()
    }

    fn read_file<'py>(&self, py: Python<'py>, path: PathBuf) -> PyResult<Bound<'py, PyBytes>> {
        let bytes =
            self.inner.files().get(&path).ok_or_else(|| {
                py_error(Error::new(ErrorCode::NotFound, "archive member not found"))
            })?;
        Ok(PyBytes::new(py, bytes))
    }

    fn save<'py>(&self, py: Python<'py>, destination: PathBuf) -> PyResult<Bound<'py, PyAny>> {
        let imported = self.inner.clone();
        future_into_py(py, async move {
            spawn_blocking(move || Ok(imported.save(destination)?)).await
        })
    }

    #[pyo3(signature = (destination, *, level="runtime"))]
    fn restore<'py>(
        &self,
        py: Python<'py>,
        destination: PathBuf,
        level: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let level =
            serde_json::from_value(serde_json::Value::String(level.to_owned())).map_err(|_| {
                py_error(Error::invalid(
                    "level",
                    "level must be data, runtime or all",
                ))
            })?;
        let imported = self.inner.clone();
        future_into_py(py, async move {
            let configuration =
                spawn_blocking(move || Ok(imported.restore_with(destination, level)?)).await?;
            Ok(Configuration::from_config(&configuration))
        })
    }
}

#[pyclass(module = "dst_server._native")]
pub(crate) struct ClusterArchive {
    filename: String,
    stream: Py<PyAny>,
    inner: Mutex<Option<native::ClusterArchive>>,
}

impl ClusterArchive {
    pub(crate) fn from_native(
        py: Python<'_>,
        mut archive: native::ClusterArchive,
    ) -> PyResult<Self> {
        // Opening the owned descriptor through procfs gives Python an independent
        // descriptor/seek position with ordinary file-object lifetime semantics.
        let stream = py
            .import("builtins")?
            .getattr("open")?
            .call1((
                format!("/proc/self/fd/{}", archive.file_mut().as_raw_fd()),
                "rb",
            ))?
            .unbind();
        Ok(Self {
            filename: archive.filename.clone(),
            stream,
            inner: Mutex::new(Some(archive)),
        })
    }

    fn copy(&self) -> PyResult<native::ClusterArchive> {
        self.inner
            .lock()
            .unwrap()
            .as_ref()
            .ok_or_else(|| PyValueError::new_err("archive is closed"))?
            .try_clone()
            .map_err(error)
    }
}

#[pymethods]
impl ClusterArchive {
    #[new]
    fn new(py: Python<'_>, filename: String, stream: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut file =
            native::memory_file().map_err(|error| PyOSError::new_err(error.to_string()))?;
        stream.call_method1("seek", (0,))?;
        loop {
            let value = stream.call_method1("read", (8 * 1024 * 1024,))?;
            let bytes = value
                .cast::<PyBytes>()
                .map_err(|_| PyTypeError::new_err("archive stream read() must return bytes"))?;
            if bytes.as_bytes().is_empty() {
                break;
            }
            if bytes.as_bytes().len() > 8 * 1024 * 1024 {
                return Err(PyValueError::new_err(
                    "archive stream read() exceeded the requested chunk size",
                ));
            }
            let bytes = bytes.as_bytes();
            py.detach(|| file.write_all(bytes))
                .map_err(|error| PyOSError::new_err(error.to_string()))?;
        }
        Self::from_native(
            py,
            native::ClusterArchive::from_file(filename, file).map_err(error)?,
        )
    }

    #[getter]
    fn filename(&self) -> &str {
        &self.filename
    }

    #[getter]
    fn stream(&self) -> &Py<PyAny> {
        &self.stream
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        self.inner.lock().unwrap().take();
        self.stream.bind(py).call_method0("close")?;
        Ok(())
    }

    fn save<'py>(&self, py: Python<'py>, path: PathBuf) -> PyResult<Bound<'py, PyAny>> {
        let archive = self.copy()?;
        future_into_py(py, async move {
            spawn_blocking(move || Ok(archive.save(path)?)).await
        })
    }

    #[pyo3(signature = (*, bucket=None, endpoint=None, region=None, access_key_id=None, secret_access_key=None, session_token=None, object_prefix="", url_prefix=None))]
    #[allow(clippy::too_many_arguments)]
    fn start_upload(
        &self,
        bucket: Option<String>,
        endpoint: Option<String>,
        region: Option<String>,
        access_key_id: Option<String>,
        secret_access_key: Option<String>,
        session_token: Option<String>,
        object_prefix: &str,
        url_prefix: Option<&str>,
    ) -> PyResult<Upload> {
        let archive = self.copy()?;
        let options = native::S3Options {
            bucket,
            endpoint,
            region,
            access_key_id,
            secret_access_key,
            session_token,
        };
        // Acquire the cancellation handle before Python can suspend. Once an
        // upload starts, every cancellation path can await multipart cleanup.
        let _runtime = pyo3_async_runtimes::tokio::get_runtime().enter();
        let store = options.build().map_err(error)?;
        let task = archive
            .start_upload(store, object_prefix, url_prefix)
            .map_err(error)?;
        Ok(Upload(task))
    }
}

#[pyclass(name = "ArchiveUpload", module = "dst_server._native")]
pub(super) struct Upload(native::UploadTask);

#[pymethods]
impl Upload {
    fn wait<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let task = self.0.clone();
        future_into_py(py, async move {
            PyJson::serialize(task.wait().await.map_err(error)?)
        })
    }

    fn cancel<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.0.request_cancel();
        let task = self.0.clone();
        future_into_py(py, async move {
            let result = task.finish().await.map_err(error)?;
            Ok(result.map(|upload| upload.key))
        })
    }
}

#[pyfunction]
#[pyo3(signature = (rooms, number, *, options=None, compression_level=None))]
pub(super) fn export_archive<'py>(
    py: Python<'py>,
    rooms: Py<RoomStore>,
    #[pyo3(from_py_with = room_number)] number: u16,
    options: Option<&Bound<'_, PyAny>>,
    compression_level: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let compression_level = level(compression_level)?;
    let options = options
        .map(|value| JsonInput::Model("ExportOptions").deserialize(value))
        .transpose()?
        .unwrap_or_default();
    future_into_py(py, async move {
        let archive = native::export_with(&rooms.get().inner, number, options, compression_level)
            .await
            .map_err(py_error)?;
        Python::attach(|py| ClusterArchive::from_native(py, archive))
    })
}

pub(crate) fn level(value: Option<&Bound<'_, PyAny>>) -> PyResult<u32> {
    let Some(value) = value else {
        return Ok(dst_server::management::ExportOptions::default().compression_level);
    };
    bounded_int(
        value,
        1,
        9,
        "compression_level must be an integer from 1 through 9",
    )
}

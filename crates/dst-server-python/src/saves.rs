//! Native Python bindings for DST save inspection, entity queries, player parsing,
//! and KLEI 1 / KLEI 1D persistent container codecs.

use std::{collections::BTreeMap, path::PathBuf};

use dst_server::saves::{self, EntityFilter, KleiEncoding};
use pyo3::{prelude::*, pybacked::PyBackedBytes};
use pyo3_async_runtimes::tokio::future_into_py;

use crate::{
    PyJson, deserialize_py,
    maps::{MapView, options},
    optional_uint, parse_enum, py_error,
    settings::{Configuration, config_files},
    spawn_blocking,
};

fn entity_filter(
    prefabs: Option<Vec<String>>,
    prefix: Option<String>,
    limit: Option<&Bound<'_, PyAny>>,
    include_data: bool,
) -> PyResult<EntityFilter> {
    Ok(EntityFilter {
        prefabs: prefabs.unwrap_or_default().into_iter().collect(),
        prefix,
        limit: optional_uint(limit, usize::MAX as u64, "limit")?,
        include_data,
    })
}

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
            .detach(|| saves::Save::from_files(files))
            .map_err(py_error)?;
        Ok(Self { inner })
    }

    #[getter]
    fn shards(&self) -> Vec<String> {
        self.inner.shards().iter().cloned().collect()
    }

    fn config(&self, py: Python<'_>) -> PyResult<Configuration> {
        let config = py.detach(|| self.inner.config()).map_err(py_error)?;
        Ok(Configuration::from_config(&config))
    }

    fn has_worlds(&self, py: Python<'_>) -> PyResult<bool> {
        py.detach(|| self.inner.has_worlds()).map_err(py_error)
    }

    fn active_session(&self, py: Python<'_>, shard: &str) -> PyResult<Option<String>> {
        py.detach(|| self.inner.active_session(shard))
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

    fn inspect<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let save = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(save.inspect().await.map_err(py_error)?)
        })
    }

    #[pyo3(signature = (shard, *, snapshot=None))]
    fn inspect_world<'py>(
        &self,
        py: Python<'py>,
        shard: String,
        snapshot: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let snapshot = crate::maps::snapshot(snapshot)?;
        let save = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(
                save.inspect_world_with(&shard, snapshot)
                    .await
                    .map_err(py_error)?,
            )
        })
    }

    #[pyo3(signature = (shard=None, *, include_raw=false))]
    fn list_players<'py>(
        &self,
        py: Python<'py>,
        shard: Option<String>,
        include_raw: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let save = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(
                save.list_players_with(shard, include_raw)
                    .await
                    .map_err(py_error)?,
            )
        })
    }

    #[pyo3(signature = (shard, *, snapshot=None, prefabs=None, prefix=None, limit=None, include_data=false))]
    #[allow(clippy::too_many_arguments)]
    fn query_entities<'py>(
        &self,
        py: Python<'py>,
        shard: String,
        snapshot: Option<&Bound<'_, PyAny>>,
        prefabs: Option<Vec<String>>,
        prefix: Option<String>,
        limit: Option<&Bound<'_, PyAny>>,
        include_data: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let snapshot = crate::maps::snapshot(snapshot)?;
        let filter = entity_filter(prefabs, prefix, limit, include_data)?;
        let save = self.inner.clone();
        future_into_py(py, async move {
            PyJson::serialize(
                save.query_entities_with(&shard, snapshot, &filter)
                    .await
                    .map_err(py_error)?,
            )
        })
    }
}

#[pyfunction]
pub(super) fn decode_klei<'py>(
    py: Python<'py>,
    data: PyBackedBytes,
) -> PyResult<Bound<'py, PyAny>> {
    future_into_py(py, async move {
        let decoded = spawn_blocking(move || Ok(saves::decode_klei(&data)?)).await?;
        Ok((decoded.encoding.as_str(), decoded.payload))
    })
}

#[pyfunction]
#[pyo3(signature = (payload, *, encoding="klei_1d"))]
pub(super) fn encode_klei<'py>(
    py: Python<'py>,
    payload: PyBackedBytes,
    encoding: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let encoding = parse_enum::<KleiEncoding>(encoding)?;
    future_into_py(
        py,
        spawn_blocking(move || Ok(saves::encode_klei(&payload, encoding)?)),
    )
}

#[pyfunction]
pub(super) fn parse_world<'py>(
    py: Python<'py>,
    data: PyBackedBytes,
) -> PyResult<Bound<'py, PyAny>> {
    future_into_py(py, async move {
        let summary = spawn_blocking(move || Ok(saves::parse_world(&data)?)).await?;
        PyJson::serialize(summary)
    })
}

#[pyfunction]
#[pyo3(signature = (data, *, prefabs=None, prefix=None, limit=None, include_data=false))]
pub(super) fn parse_world_entities<'py>(
    py: Python<'py>,
    data: PyBackedBytes,
    prefabs: Option<Vec<String>>,
    prefix: Option<String>,
    limit: Option<&Bound<'_, PyAny>>,
    include_data: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let filter = entity_filter(prefabs, prefix, limit, include_data)?;
    future_into_py(py, async move {
        let result =
            spawn_blocking(move || Ok(saves::parse_world_entities(&data, &filter)?)).await?;
        PyJson::serialize(result)
    })
}

#[pyfunction]
#[pyo3(signature = (data, *, include_raw=false))]
pub(super) fn parse_player<'py>(
    py: Python<'py>,
    data: PyBackedBytes,
    include_raw: bool,
) -> PyResult<Bound<'py, PyAny>> {
    future_into_py(py, async move {
        let player = spawn_blocking(move || Ok(saves::parse_player(&data, include_raw)?)).await?;
        PyJson::serialize(player)
    })
}

#[pyfunction]
pub(super) fn inspect_save<'py>(py: Python<'py>, source: PathBuf) -> PyResult<Bound<'py, PyAny>> {
    future_into_py(py, async move {
        PyJson::serialize(saves::inspect(source).await.map_err(py_error)?)
    })
}

#[pyfunction]
#[pyo3(signature = (source, *, shard=None, snapshot=None))]
pub(super) fn inspect_world<'py>(
    py: Python<'py>,
    source: PathBuf,
    shard: Option<String>,
    snapshot: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let snapshot = crate::maps::snapshot(snapshot)?;
    future_into_py(py, async move {
        PyJson::serialize(
            saves::inspect_world(source, shard, snapshot)
                .await
                .map_err(py_error)?,
        )
    })
}

#[pyfunction]
#[pyo3(signature = (source, *, shard=None, include_raw=false))]
pub(super) fn list_players<'py>(
    py: Python<'py>,
    source: PathBuf,
    shard: Option<String>,
    include_raw: bool,
) -> PyResult<Bound<'py, PyAny>> {
    future_into_py(py, async move {
        PyJson::serialize(
            saves::list_players(source, shard, include_raw)
                .await
                .map_err(py_error)?,
        )
    })
}

#[pyfunction]
#[pyo3(signature = (source, *, shard=None, snapshot=None, prefabs=None, prefix=None, limit=None, include_data=false))]
#[allow(clippy::too_many_arguments)]
pub(super) fn query_entities<'py>(
    py: Python<'py>,
    source: PathBuf,
    shard: Option<String>,
    snapshot: Option<&Bound<'_, PyAny>>,
    prefabs: Option<Vec<String>>,
    prefix: Option<String>,
    limit: Option<&Bound<'_, PyAny>>,
    include_data: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let snapshot = crate::maps::snapshot(snapshot)?;
    let filter = entity_filter(prefabs, prefix, limit, include_data)?;
    future_into_py(py, async move {
        PyJson::serialize(
            saves::query_entities(source, shard, snapshot, filter)
                .await
                .map_err(py_error)?,
        )
    })
}

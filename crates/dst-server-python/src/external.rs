use std::{collections::HashMap, str::FromStr, sync::Arc, time::Duration};

use dst_server::{
    external::{self, KleiConfig, Platform, Region, RoomQuery},
    model,
};
use pyo3::{exceptions::PyValueError, prelude::*, types::PyMapping};
use pyo3_async_runtimes::tokio::future_into_py;
use serde::{Serialize, de::DeserializeOwned};

use crate::{PyJson, deserialize_py, from_python, py_error};

#[pyclass(module = "dst_server._native")]
pub(super) struct KleiClient {
    inner: Arc<external::KleiClient>,
}

fn duration(seconds: f64, field: &str) -> PyResult<Duration> {
    Duration::try_from_secs_f64(seconds).map_err(|_| {
        PyValueError::new_err(format!("{field} must be a finite, nonnegative duration"))
    })
}

fn parse_or_all<T>(values: Option<Vec<String>>, all: &[T]) -> PyResult<Vec<T>>
where
    T: FromStr<Err = model::Error> + Clone,
{
    values.map_or_else(
        || Ok(all.to_vec()),
        |values| {
            values
                .iter()
                .map(|value| value.parse().map_err(py_error))
                .collect()
        },
    )
}

fn serialized(value: impl Serialize) -> PyResult<PyJson> {
    PyJson::serialize_with(value, "Klei response could not be converted")
}

fn search_filter<T: Default + DeserializeOwned>(
    value: Option<&Bound<'_, PyMapping>>,
) -> PyResult<T> {
    match value {
        Some(value) => deserialize_py(value),
        None => Ok(T::default()),
    }
}

/// Read the static fields in a Klei room's data string without executing Lua.
#[pyfunction]
pub(super) fn parse_room_data(source: &str) -> PyResult<PyJson> {
    let fields = external::parse_room_data(source).map_err(py_error)?;
    Ok(PyJson(fields.into()))
}

/// Decode progress from a room's data and season, including missing or invalid data.
#[pyfunction]
#[pyo3(signature = (data, season=None))]
pub(super) fn parse_room_progress(data: Option<&str>, season: Option<&str>) -> PyResult<PyJson> {
    serialized(external::parse_room_progress(data, season))
}

#[pymethods]
impl KleiClient {
    #[new]
    #[pyo3(signature = (access_token=None, *, endpoints=None, request_timeout=30.0, connect_timeout=10.0, max_response_bytes=33_554_432, lobby_concurrency=8, room_concurrency=24))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        access_token: Option<String>,
        endpoints: Option<HashMap<String, String>>,
        request_timeout: f64,
        connect_timeout: f64,
        max_response_bytes: usize,
        lobby_concurrency: usize,
        room_concurrency: usize,
    ) -> PyResult<Self> {
        let mut config = KleiConfig {
            access_token,
            request_timeout: duration(request_timeout, "request_timeout")?,
            connect_timeout: duration(connect_timeout, "connect_timeout")?,
            max_response_bytes,
            lobby_concurrency,
            room_concurrency,
            ..KleiConfig::default()
        };
        for (key, value) in endpoints.unwrap_or_default() {
            let field = match key.as_str() {
                "builds" => &mut config.endpoints.builds,
                "versions" => &mut config.endpoints.versions,
                "regions" => &mut config.endpoints.regions,
                "lobby" => &mut config.endpoints.lobby,
                "room" => &mut config.endpoints.room,
                _ => return Err(PyValueError::new_err("unknown Klei endpoint name")),
            };
            *field = value;
        }
        Ok(Self {
            inner: Arc::new(external::KleiClient::new(config).map_err(py_error)?),
        })
    }

    #[pyo3(signature = (version_type="release"))]
    fn get_latest_build<'py>(
        &self,
        py: Python<'py>,
        version_type: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let client = self.inner.clone();
        let version_type = version_type.to_owned();
        future_into_py(py, async move {
            client
                .get_latest_build(&version_type)
                .await
                .map_err(py_error)
        })
    }

    fn get_versions<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let client = self.inner.clone();
        future_into_py(py, async move {
            serialized(client.get_versions().await.map_err(py_error)?)
        })
    }

    #[pyo3(signature = (branch="release"))]
    fn get_version_summary<'py>(
        &self,
        py: Python<'py>,
        branch: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let client = self.inner.clone();
        let branch = branch.to_owned();
        future_into_py(py, async move {
            serialized(client.get_version_summary(&branch).await)
        })
    }

    fn get_regions<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let client = self.inner.clone();
        future_into_py(
            py,
            async move { client.get_regions().await.map_err(py_error) },
        )
    }

    #[pyo3(signature = (region, platform="Steam"))]
    fn lobby<'py>(
        &self,
        py: Python<'py>,
        region: &str,
        platform: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let region = region.parse().map_err(py_error)?;
        let platform = platform.parse().map_err(py_error)?;
        let client = self.inner.clone();
        future_into_py(py, async move {
            serialized(client.lobby(region, platform).await.map_err(py_error)?)
        })
    }

    fn room<'py>(
        &self,
        py: Python<'py>,
        row_id: String,
        region: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let region = region.parse().map_err(py_error)?;
        let client = self.inner.clone();
        future_into_py(py, async move {
            serialized(client.room(&row_id, region).await.map_err(py_error)?)
        })
    }

    #[pyo3(signature = (regions=None, platforms=None))]
    fn get_lobbies<'py>(
        &self,
        py: Python<'py>,
        regions: Option<Vec<String>>,
        platforms: Option<Vec<String>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let regions = parse_or_all(regions, &Region::ALL)?;
        let platforms = parse_or_all(platforms, &Platform::ALL)?;
        let client = self.inner.clone();
        future_into_py(py, async move {
            serialized(client.get_lobbies(&regions, &platforms).await)
        })
    }

    fn get_rooms<'py>(
        &self,
        py: Python<'py>,
        rooms: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let rooms = from_python(rooms)?;
        // Serde also accepts positional structs and object-encoded enum variants.
        if rooms
            .as_array()
            .is_none_or(|items| items.iter().any(|room| !room["region"].is_string()))
        {
            return Err(PyValueError::new_err(
                "rooms must contain mappings with a region string",
            ));
        }
        let rooms: Vec<RoomQuery> = serde_json::from_value(rooms).map_err(|_| {
            PyValueError::new_err("each room must contain only row_id and a supported region")
        })?;
        let client = self.inner.clone();
        future_into_py(py, async move {
            serialized(client.get_rooms(rooms).await.map_err(py_error)?)
        })
    }

    fn discover_rooms<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let client = self.inner.clone();
        future_into_py(py, async move {
            serialized(client.discover_rooms().await.map_err(py_error)?)
        })
    }

    #[pyo3(signature = (r#where=None, *, regions=None, platforms=None))]
    fn search_lobbies<'py>(
        &self,
        py: Python<'py>,
        r#where: Option<&Bound<'_, PyMapping>>,
        regions: Option<Vec<String>>,
        platforms: Option<Vec<String>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let regions = parse_or_all(regions, &Region::ALL)?;
        let platforms = parse_or_all(platforms, &Platform::ALL)?;
        let filter = search_filter(r#where)?;
        let client = self.inner.clone();
        future_into_py(py, async move {
            let result = client.search_lobbies(&regions, &platforms, &filter).await;
            serialized(result.map_err(py_error)?)
        })
    }

    #[pyo3(signature = (r#where=None, *, regions=None, platforms=None))]
    fn search_rooms<'py>(
        &self,
        py: Python<'py>,
        r#where: Option<&Bound<'_, PyMapping>>,
        regions: Option<Vec<String>>,
        platforms: Option<Vec<String>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let regions = parse_or_all(regions, &Region::ALL)?;
        let platforms = parse_or_all(platforms, &Platform::ALL)?;
        if let Some(value) = r#where
            && value.contains("lobby")?
        {
            value.get_item("lobby")?.cast::<PyMapping>()?;
        }
        let filter = search_filter(r#where)?;
        let client = self.inner.clone();
        future_into_py(py, async move {
            let result = client.search_rooms(&regions, &platforms, &filter).await;
            serialized(result.map_err(py_error)?)
        })
    }
}

use std::{str::FromStr, sync::Arc};

use dst_server::{
    Error,
    klei::{
        self, BatchOptions, KleiConfig, Platform, RequestOptions, RoomQuery, SearchOptions,
        VersionOptions,
    },
};
use pyo3::{prelude::*, types::PyMapping};
use pyo3_async_runtimes::tokio::future_into_py;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{PyJson, bounded_int, deserialize_py, duration, from_python, py_error};

#[pyclass(frozen, module = "dst_server._native")]
pub(super) struct KleiClient {
    inner: Arc<klei::KleiClient>,
}

fn count(value: Option<&Bound<'_, PyAny>>, field: &str) -> PyResult<Option<usize>> {
    value
        .map(|value| {
            let message = "expected a nonnegative integer";
            bounded_int(value, 0, usize::MAX as u64, message)
                .map_err(|_| py_error(Error::invalid(field, message)))
        })
        .transpose()
}

fn parse_selection<T: FromStr<Err = Error>>(
    values: Option<Vec<String>>,
) -> PyResult<Option<Vec<T>>> {
    values
        .map(|values| {
            values
                .iter()
                .map(|value| value.parse().map_err(py_error))
                .collect()
        })
        .transpose()
}

fn search_options<F: Default + DeserializeOwned>(
    filter: Option<&Bound<'_, PyMapping>>,
    regions: Option<Vec<String>>,
    platforms: Option<Vec<String>>,
    concurrency: Option<&Bound<'_, PyAny>>,
    timeout: Option<&Bound<'_, PyAny>>,
) -> PyResult<SearchOptions<F>> {
    Ok(SearchOptions {
        filter: search_filter(filter)?,
        regions: parse_selection(regions)?,
        platforms: parse_selection(platforms)?,
        concurrency: count(concurrency, "concurrency")?,
        timeout: duration(timeout, "timeout")?,
    })
}

fn serialized(value: impl Serialize) -> PyResult<PyJson> {
    PyJson::serialize_with(value, "Klei response could not be converted")
}

fn search_filter<T: Default + DeserializeOwned>(
    value: Option<&Bound<'_, PyMapping>>,
) -> PyResult<T> {
    let Some(value) = value else {
        return Ok(T::default());
    };
    let invalid = || py_error(Error::invalid("filter", "invalid Klei search filter"));
    let filter = from_python(value).map_err(|_| invalid())?;
    let invalid_fields = |value: &Value| {
        value
            .as_object()
            .is_none_or(|fields| fields.values().any(Value::is_null))
    };
    if invalid_fields(&filter) || filter.get("lobby").is_some_and(invalid_fields) {
        return Err(invalid());
    }
    serde_json::from_value(filter).map_err(|_| invalid())
}

/// Read the static fields in a Klei room's data string without executing Lua.
#[pyfunction]
pub(super) fn parse_room_data(source: &str) -> PyResult<PyJson> {
    let fields = klei::parse_room_data(source).map_err(py_error)?;
    Ok(PyJson(fields.into()))
}

/// Decode progress from a room's data and season, including missing or invalid data.
#[pyfunction]
#[pyo3(signature = (data, season=None))]
pub(super) fn parse_room_progress(data: Option<&str>, season: Option<&str>) -> PyResult<PyJson> {
    serialized(klei::parse_room_progress(data, season))
}

impl KleiClient {
    fn query<'py, T: Serialize, F>(
        &self,
        py: Python<'py>,
        run: impl FnOnce(Arc<klei::KleiClient>) -> F,
    ) -> PyResult<Bound<'py, PyAny>>
    where
        F: Future<Output = dst_server::Result<T>> + Send + 'static,
    {
        let request = run(self.inner.clone());
        future_into_py(
            py,
            async move { serialized(request.await.map_err(py_error)?) },
        )
    }
}

#[pymethods]
impl KleiClient {
    #[new]
    #[pyo3(signature = (access_token=None, *, endpoints=None, proxy=None, branch=None, regions=None, platforms=None, timeout=None, connect_timeout=None, max_response_bytes=None, lobby_concurrency=None, room_concurrency=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        access_token: Option<String>,
        endpoints: Option<&Bound<'_, PyMapping>>,
        proxy: Option<String>,
        branch: Option<String>,
        regions: Option<Vec<String>>,
        platforms: Option<Vec<String>>,
        timeout: Option<&Bound<'_, PyAny>>,
        connect_timeout: Option<&Bound<'_, PyAny>>,
        max_response_bytes: Option<&Bound<'_, PyAny>>,
        lobby_concurrency: Option<&Bound<'_, PyAny>>,
        room_concurrency: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let defaults = KleiConfig::default();
        let config = KleiConfig {
            access_token,
            proxy: proxy.map(Into::into),
            endpoints: match endpoints {
                Some(endpoints) => deserialize_py(endpoints)
                    .map_err(|_| py_error(Error::invalid("endpoints", "invalid Klei endpoints")))?,
                None => defaults.endpoints,
            },
            branch: branch.unwrap_or(defaults.branch),
            regions: parse_selection(regions)?.unwrap_or(defaults.regions),
            platforms: parse_selection(platforms)?.unwrap_or(defaults.platforms),
            timeout: duration(timeout, "timeout")?.unwrap_or(defaults.timeout),
            connect_timeout: duration(connect_timeout, "connect_timeout")?
                .unwrap_or(defaults.connect_timeout),
            max_response_bytes: count(max_response_bytes, "max_response_bytes")?
                .unwrap_or(defaults.max_response_bytes),
            lobby_concurrency: count(lobby_concurrency, "lobby_concurrency")?
                .unwrap_or(defaults.lobby_concurrency),
            room_concurrency: count(room_concurrency, "room_concurrency")?
                .unwrap_or(defaults.room_concurrency),
        };
        Ok(Self {
            inner: Arc::new(klei::KleiClient::new_with(config).map_err(py_error)?),
        })
    }

    #[pyo3(signature = (*, branch=None, timeout=None))]
    fn get_latest_build<'py>(
        &self,
        py: Python<'py>,
        branch: Option<String>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = VersionOptions {
            branch,
            timeout: duration(timeout, "timeout")?,
        };
        self.query(py, |client| async move {
            client.get_latest_build_with(options).await
        })
    }

    #[pyo3(signature = (*, timeout=None))]
    fn get_versions<'py>(
        &self,
        py: Python<'py>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = RequestOptions {
            timeout: duration(timeout, "timeout")?,
        };
        self.query(py, |client| async move {
            client.get_versions_with(options).await
        })
    }

    #[pyo3(signature = (*, branch=None, timeout=None))]
    fn get_version_summary<'py>(
        &self,
        py: Python<'py>,
        branch: Option<String>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = VersionOptions {
            branch,
            timeout: duration(timeout, "timeout")?,
        };
        self.query(py, |client| async move {
            client.get_version_summary_with(options).await
        })
    }

    #[pyo3(signature = (*, timeout=None))]
    fn get_regions<'py>(
        &self,
        py: Python<'py>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = RequestOptions {
            timeout: duration(timeout, "timeout")?,
        };
        self.query(py, |client| async move {
            client.get_regions_with(options).await
        })
    }

    #[pyo3(signature = (region, platform=None, *, timeout=None))]
    fn get_lobby<'py>(
        &self,
        py: Python<'py>,
        region: &str,
        platform: Option<&str>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let region = region.parse().map_err(py_error)?;
        let platform = platform
            .map(Platform::from_str)
            .transpose()
            .map_err(py_error)?;
        let options = RequestOptions {
            timeout: duration(timeout, "timeout")?,
        };
        self.query(py, |client| async move {
            client.get_lobby_with(region, platform, options).await
        })
    }

    #[pyo3(signature = (row_id, region, *, timeout=None))]
    fn get_room<'py>(
        &self,
        py: Python<'py>,
        row_id: String,
        region: &str,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let region = region.parse().map_err(py_error)?;
        let options = RequestOptions {
            timeout: duration(timeout, "timeout")?,
        };
        self.query(py, |client| async move {
            client.get_room_with(&row_id, region, options).await
        })
    }

    #[pyo3(signature = (*, regions=None, platforms=None, concurrency=None, timeout=None))]
    fn get_lobbies<'py>(
        &self,
        py: Python<'py>,
        regions: Option<Vec<String>>,
        platforms: Option<Vec<String>>,
        concurrency: Option<&Bound<'_, PyAny>>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = search_options(None, regions, platforms, concurrency, timeout)?;
        self.query(py, |client| async move {
            client.get_lobbies_with(options).await
        })
    }

    #[pyo3(signature = (rooms, *, concurrency=None, timeout=None))]
    fn get_rooms<'py>(
        &self,
        py: Python<'py>,
        rooms: &Bound<'_, PyAny>,
        concurrency: Option<&Bound<'_, PyAny>>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let invalid = || {
            py_error(Error::invalid(
                "rooms",
                "expected a valid row_id and region for each room",
            ))
        };
        let rooms = from_python(rooms).map_err(|_| invalid())?;
        // Serde also accepts positional structs and object-encoded enum variants.
        if rooms
            .as_array()
            .is_none_or(|items| items.iter().any(|room| !room["region"].is_string()))
        {
            return Err(invalid());
        }
        let rooms: Vec<RoomQuery> = serde_json::from_value(rooms).map_err(|_| invalid())?;
        let options = BatchOptions {
            concurrency: count(concurrency, "concurrency")?,
            timeout: duration(timeout, "timeout")?,
        };
        self.query(py, |client| async move {
            client.get_rooms_with(rooms, options).await
        })
    }

    #[pyo3(signature = (*, regions=None, platforms=None, concurrency=None, timeout=None))]
    fn discover_rooms<'py>(
        &self,
        py: Python<'py>,
        regions: Option<Vec<String>>,
        platforms: Option<Vec<String>>,
        concurrency: Option<&Bound<'_, PyAny>>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = search_options(None, regions, platforms, concurrency, timeout)?;
        self.query(py, |client| async move {
            client.discover_rooms_with(options).await
        })
    }

    #[pyo3(signature = (*, filter=None, regions=None, platforms=None, concurrency=None, timeout=None))]
    fn search_lobbies<'py>(
        &self,
        py: Python<'py>,
        filter: Option<&Bound<'_, PyMapping>>,
        regions: Option<Vec<String>>,
        platforms: Option<Vec<String>>,
        concurrency: Option<&Bound<'_, PyAny>>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = search_options(filter, regions, platforms, concurrency, timeout)?;
        self.query(py, |client| async move {
            client.search_lobbies_with(options).await
        })
    }

    #[pyo3(signature = (*, filter=None, regions=None, platforms=None, concurrency=None, timeout=None))]
    fn search_rooms<'py>(
        &self,
        py: Python<'py>,
        filter: Option<&Bound<'_, PyMapping>>,
        regions: Option<Vec<String>>,
        platforms: Option<Vec<String>>,
        concurrency: Option<&Bound<'_, PyAny>>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = search_options(filter, regions, platforms, concurrency, timeout)?;
        self.query(py, |client| async move {
            client.search_rooms_with(options).await
        })
    }
}

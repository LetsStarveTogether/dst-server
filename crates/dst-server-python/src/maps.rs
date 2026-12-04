//! Python handles own maps independently of any server process or job directory.

use std::{collections::BTreeMap, num::NonZeroUsize, path::PathBuf, sync::Arc, time::Duration};

use dst_server::{
    maps::{self, GridLayer, Layer, MapFields, RenderOptions},
    worldgen::{self, NativeGeneration},
    worldgen_batch,
};
use pyo3::{
    exceptions::{PyRuntimeError, PyValueError},
    prelude::*,
    types::{PyBytes, PyDict},
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::Mutex;

use crate::{anyhow_error, archive::ImportedCluster, from_python, to_python};

fn options<T: Default + DeserializeOwned>(value: Option<&Bound<'_, PyAny>>) -> PyResult<T> {
    let Some(obj) = value else {
        return Ok(T::default());
    };
    if let Ok(bytes) = obj.cast::<PyBytes>() {
        return serde_json::from_slice(bytes.as_bytes())
            .map_err(|e| PyValueError::new_err(e.to_string()));
    }
    serde_json::from_value(from_python(obj)?).map_err(|e| PyValueError::new_err(e.to_string()))
}

fn object(py: Python<'_>, value: impl Serialize) -> PyResult<Py<PyAny>> {
    to_python(
        py,
        serde_json::to_value(value).map_err(|e| PyValueError::new_err(e.to_string()))?,
    )
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> PyResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| PyRuntimeError::new_err(e.to_string()))?
        .map_err(anyhow_error)
}

fn parse<T: DeserializeOwned>(value: &str) -> PyResult<T> {
    serde_json::from_value(value.into()).map_err(|e| PyValueError::new_err(e.to_string()))
}

fn duration(seconds: f64) -> PyResult<Duration> {
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|d| !d.is_zero())
        .ok_or_else(|| PyValueError::new_err("timeout must be positive and finite"))
}

#[pyclass(name = "MapView", module = "dst_server._native", frozen)]
struct MapView(Arc<maps::MapView>);

impl From<maps::MapView> for MapView {
    fn from(value: maps::MapView) -> Self {
        Self(Arc::new(value))
    }
}

impl MapView {
    fn encode<'py>(
        &self,
        py: Python<'py>,
        encode: fn(&maps::MapView) -> anyhow::Result<Vec<u8>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let map = self.0.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let data = blocking(move || encode(&map)).await?;
            Ok(Python::attach(|py| PyBytes::new(py, &data).unbind()))
        })
    }
}

async fn decode_bytes(
    bytes: Py<PyBytes>,
    decode: impl FnOnce(&[u8]) -> anyhow::Result<maps::MapView> + Send + 'static,
) -> PyResult<maps::MapView> {
    blocking(move || {
        Python::attach(|py| {
            let data = bytes.bind(py).as_bytes();
            py.detach(|| decode(data))
        })
    })
    .await
}

fn selected<'a, T>(layer: Option<&'a Layer<T>>, name: &str) -> PyResult<Option<&'a T>> {
    match layer {
        Some(Layer::Present(value)) => Ok(Some(value)),
        Some(Layer::Missing) => Ok(None),
        Some(Layer::NotRequested) | None => Err(PyValueError::new_err(format!(
            "{name:?} was not requested when reading the map"
        ))),
    }
}

#[pymethods]
impl MapView {
    #[getter]
    fn width(&self) -> u32 {
        self.0.width
    }

    #[getter]
    fn height(&self) -> u32 {
        self.0.height
    }

    #[getter]
    fn origin(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        object(py, &self.0.origin)
    }

    #[getter]
    fn tile_names(&self) -> BTreeMap<u16, String> {
        self.0.tile_names.clone()
    }

    /// Row-major terrain IDs, encoded as little-endian unsigned 16-bit integers.
    #[getter]
    fn tiles<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &maps::grid_bytes(&self.0.tiles))
    }

    #[getter]
    fn roads(&self, py: Python<'_>) -> PyResult<Option<BTreeMap<u32, Py<PyAny>>>> {
        selected(Some(&self.0.roads), "roads")?
            .map(|roads| {
                roads
                    .iter()
                    .map(|(&id, road)| Ok((id, object(py, road)?)))
                    .collect()
            })
            .transpose()
    }

    #[getter]
    fn topology(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        selected(Some(&self.0.topology), "topology")?
            .map(|value| to_python(py, value.clone()))
            .transpose()
    }

    #[getter]
    fn adjacency(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        selected(Some(&self.0.adjacency), "adjacency")?
            .map(|value| to_python(py, value.clone()))
            .transpose()
    }

    /// Read one selected auxiliary grid as little-endian u16 bytes. A missing grid returns None.
    fn grid<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Option<Bound<'py, PyBytes>>> {
        Ok(
            selected(self.0.grids.get(&parse::<GridLayer>(name)?), name)?
                .map(|values| PyBytes::new(py, &maps::grid_bytes(values))),
        )
    }

    /// Positions and references for one selected prefab. An available group with no instances is empty.
    fn entities(&self, py: Python<'_>, prefab: &str) -> PyResult<Option<Py<PyAny>>> {
        selected(self.0.entities.get(prefab), prefab)?
            .map(|records| object(py, records))
            .transpose()
    }

    /// Serialize the map for storage or transfer.
    fn to_cbor<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.encode(py, maps::MapView::to_cbor)
    }

    #[staticmethod]
    fn from_cbor(py: Python<'_>, data: Py<PyBytes>) -> PyResult<Bound<'_, PyAny>> {
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            decode_bytes(data, maps::MapView::from_cbor)
                .await
                .map(MapView::from)
        })
    }

    /// Inspect the data selected when this view was read.
    fn to_json<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.encode(py, |map| Ok(serde_json::to_vec(map)?))
    }

    #[pyo3(signature = (format, *, options=None))]
    fn render<'py>(
        &self,
        py: Python<'py>,
        format: &str,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let format = format.parse().map_err(anyhow_error)?;
        let options = options.map(|obj| obj.clone().unbind());
        let map = self.0.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let image = tokio::task::spawn_blocking(move || -> PyResult<_> {
                let settings = Python::attach(|py| -> PyResult<RenderOptions> {
                    let Some(value) = options.as_ref().map(|value| value.bind(py)) else {
                        return Ok(RenderOptions::default());
                    };
                    let parsed = if let Ok(raw) = value.cast::<PyBytes>() {
                        let bytes = raw.as_bytes();
                        py.detach(|| serde_json::from_slice(bytes))
                    } else {
                        // A preview may include every cell and a complete u16 palette.
                        let limit = map.tiles.len() + usize::from(u16::MAX) + 32;
                        let value = crate::read_json_fields(value, 0, &mut 0, limit, true)?;
                        py.detach(|| serde_json::from_value(value))
                    };
                    parsed.map_err(|error| PyValueError::new_err(error.to_string()))
                })?;
                map.render(format, &settings).map_err(anyhow_error)
            })
            .await
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))??;
            Ok(Python::attach(|py| PyBytes::new(py, &image).unbind()))
        })
    }

    #[pyo3(signature = (other, *, fields=None))]
    fn compare<'py>(
        &self,
        py: Python<'py>,
        other: &Self,
        fields: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let fields = options(fields)?;
        let (left, right) = (self.0.clone(), other.0.clone());
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let diff = blocking(move || left.compare(&right, &fields)).await?;
            Python::attach(|py| object(py, diff))
        })
    }

    fn compare_terrain_region<'py>(
        &self,
        py: Python<'py>,
        other: &Self,
        region: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let region: maps::TerrainRegion = serde_json::from_value(from_python(region)?)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        let (left, right) = (self.0.clone(), other.0.clone());
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let diff = blocking(move || left.compare_terrain_region(&right, &region)).await?;
            Python::attach(|py| object(py, diff))
        })
    }
}

enum MapInput {
    Path(PathBuf),
    Imported(Arc<dst_server::archive::ImportedCluster>),
    World(Py<PyBytes>),
}

impl MapInput {
    fn from_python(source: &Bound<'_, PyAny>) -> PyResult<Self> {
        if let Ok(archive) = source.extract::<PyRef<'_, ImportedCluster>>() {
            Ok(Self::Imported(archive.inner.clone()))
        } else if let Ok(bytes) = source.cast::<PyBytes>() {
            Ok(Self::World(bytes.clone().unbind()))
        } else {
            Ok(Self::Path(source.extract()?))
        }
    }

    fn world_bytes<'a>(&'a self, py: Python<'a>) -> anyhow::Result<std::borrow::Cow<'a, [u8]>> {
        match self {
            Self::Path(path) => Ok(py.detach(|| maps::read_world_bytes(path))?.into()),
            Self::World(bytes) => Ok(bytes.bind(py).as_bytes().into()),
            Self::Imported(_) => {
                anyhow::bail!("expected file bytes or a file path")
            }
        }
    }
}

#[pyfunction]
fn read_image_origin<'py>(
    py: Python<'py>,
    source: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let source = MapInput::from_python(source)?;
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        let origin = blocking(move || match source {
            MapInput::Path(path) => maps::read_image_origin(&path),
            MapInput::World(bytes) => Python::attach(|py| {
                let data = bytes.bind(py).as_bytes();
                py.detach(|| maps::ImageOrigin::read(data))
            }),
            MapInput::Imported(_) => anyhow::bail!("expected an image file or its bytes"),
        })
        .await?;
        Python::attach(|py| object(py, origin))
    })
}

#[pyfunction]
fn compare_generated<'py>(
    py: Python<'py>,
    left: &Bound<'_, PyAny>,
    right: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let left = MapInput::from_python(left)?;
    let right = MapInput::from_python(right)?;
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        let result = blocking(move || {
            Python::attach(|py| {
                let a = left.world_bytes(py)?;
                let b = right.world_bytes(py)?;
                py.detach(|| maps::compare_generated(&a, &b))
            })
        })
        .await?;
        Python::attach(|py| object(py, result))
    })
}

#[pyfunction]
#[pyo3(signature = (source, *, shard=None, snapshot=None, fields=None))]
fn read_map<'py>(
    py: Python<'py>,
    source: &Bound<'_, PyAny>,
    shard: Option<String>,
    snapshot: Option<u64>,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let fields: MapFields = options(fields)?;
    let source = MapInput::from_python(source)?;
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        let map = match source {
            MapInput::Path(path) => maps::read_path(path, shard, snapshot, fields)
                .await
                .map_err(anyhow_error)?,
            MapInput::Imported(archive) => {
                let shard = shard.ok_or_else(|| {
                    PyValueError::new_err("reading a cluster archive requires a shard")
                })?;
                blocking(move || Ok(maps::read_imported(&archive, &shard, snapshot, &fields)?.map))
                    .await?
            }
            MapInput::World(bytes) => {
                if shard.is_some() || snapshot.is_some() {
                    return Err(PyValueError::new_err(
                        "a standalone world file does not select a shard or snapshot",
                    ));
                }
                decode_bytes(bytes, move |data| maps::decode(data, &fields)).await?
            }
        };
        Ok(MapView::from(map))
    })
}

#[pyfunction]
#[pyo3(signature = (room, *, fields=None, timeout=120.0, snapshots=None))]
fn refresh_maps<'py>(
    py: Python<'py>,
    room: PathBuf,
    fields: Option<&Bound<'_, PyAny>>,
    timeout: f64,
    snapshots: Option<PathBuf>,
) -> PyResult<Bound<'py, PyAny>> {
    let fields = options(fields)?;
    let timeout = duration(timeout)?;
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        let saved = maps::refresh_room(room.clone(), fields, timeout)
            .await
            .map_err(anyhow_error)?;
        if let Some(destination) = snapshots {
            let selected = saved
                .values()
                .map(|map| map.source.clone())
                .collect::<Vec<_>>();
            blocking(move || {
                maps::export_snapshots(
                    &dst_server::files::RoomReader::open(room)?,
                    &selected,
                    &destination,
                )
            })
            .await?;
        }
        Ok(saved
            .into_iter()
            .map(|(name, saved)| (name, MapView::from(saved.map)))
            .collect::<BTreeMap<_, _>>())
    })
}

#[pyclass(name = "NativeJob", module = "dst_server._native", frozen)]
struct Job(worldgen::NativeJob);

#[pyfunction]
fn export_map_snapshots<'py>(
    py: Python<'py>,
    room: PathBuf,
    selected: &Bound<'_, PyAny>,
    destination: PathBuf,
) -> PyResult<Bound<'py, PyAny>> {
    let selected: Vec<maps::SnapshotRef> = serde_json::from_value(from_python(selected)?)
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        blocking(move || {
            maps::export_snapshots(
                &dst_server::files::RoomReader::open(room)?,
                &selected,
                &destination,
            )
        })
        .await
    })
}

#[pymethods]
impl Job {
    #[new]
    #[pyo3(signature = (source, install, *, seeds=None, stage="after_startup", timeout=900.0, snapshots=None, playable=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        source: PathBuf,
        install: PathBuf,
        seeds: Option<BTreeMap<String, u32>>,
        stage: &str,
        timeout: f64,
        snapshots: Option<PathBuf>,
        playable: Option<PathBuf>,
    ) -> PyResult<Self> {
        let mut job = worldgen::NativeJob::new(source, install);
        job.seeds = seeds.unwrap_or_default();
        job.stage = parse(stage)?;
        job.timeout = duration(timeout)?;
        job.snapshots = snapshots;
        job.playable = playable;
        Ok(Self(job))
    }
}

fn generation(py: Python<'_>, value: NativeGeneration) -> PyResult<Py<PyAny>> {
    let result = PyDict::new(py);
    let shards = PyDict::new(py);
    for (name, shard) in value.shards {
        let data = object(py, shard.capture)?;
        data.bind(py).set_item("map", MapView::from(shard.map))?;
        shards.set_item(name, data)?;
    }
    result.set_item("shards", shards)?;
    Ok(result.into_any().unbind())
}

fn vanilla_shard(py: Python<'_>, world: worldgen::VanillaShardMap) -> PyResult<Py<PyAny>> {
    let result = PyDict::new(py);
    result.set_item("attempt", world.attempt)?;
    result.set_item("map", MapView::from(world.map))?;
    Ok(result.into_any().unbind())
}

fn generated_vanilla_room(
    py: Python<'_>,
    room: worldgen::VanillaGeneration,
) -> PyResult<Py<PyAny>> {
    let shards = PyDict::new(py);
    for (name, world) in room {
        shards.set_item(name, vanilla_shard(py, world)?)?;
    }
    let result = PyDict::new(py);
    result.set_item("shards", shards)?;
    Ok(result.into_any().unbind())
}

#[pyfunction]
#[pyo3(signature = (source, *, seeds=None, snapshots=None, playable=None, fields=None))]
fn start_vanilla(
    source: PathBuf,
    seeds: Option<BTreeMap<String, u32>>,
    snapshots: Option<PathBuf>,
    playable: Option<PathBuf>,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let fields = options(fields)?;
    let job = worldgen_batch::GenerationBatch::single(move |cancel| {
        let source = worldgen::read_vanilla_room(&source)?;
        worldgen::generate_vanilla(
            &source,
            &seeds.unwrap_or_default(),
            &fields,
            worldgen::GenerationOutput {
                snapshots: snapshots.as_deref(),
                playable: playable.as_deref(),
                cancel: Some(&cancel),
            },
        )
    });
    Ok(GenerationBatch::new(Output::VanillaRooms(job)))
}

#[pyfunction]
#[pyo3(signature = (seed, *, source=None, session=None, snapshots=None, playable=None, fields=None))]
fn start_surface(
    seed: u32,
    source: Option<PathBuf>,
    session: Option<String>,
    snapshots: Option<PathBuf>,
    playable: Option<PathBuf>,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let fields = options(fields)?;
    let job = worldgen_batch::GenerationBatch::single(move |cancel| {
        let source = source
            .as_deref()
            .map(worldgen::read_vanilla_surface)
            .transpose()?;
        worldgen::generate_surface(
            seed,
            source.as_ref(),
            &fields,
            session.as_deref(),
            worldgen::GenerationOutput {
                snapshots: snapshots.as_deref(),
                playable: playable.as_deref(),
                cancel: Some(&cancel),
            },
        )
    });
    Ok(GenerationBatch::new(Output::SurfaceWorlds(job)))
}

#[pyfunction]
#[pyo3(signature = (seeds, *, jobs=1, source=None, fields=None))]
fn surface_world_batch(
    seeds: &Bound<'_, PyAny>,
    jobs: usize,
    source: Option<PathBuf>,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let seeds = inputs(seeds, |item| item.extract::<u32>())?;
    let batch =
        worldgen_batch::try_surface_worlds(job_count(jobs)?, seeds, source, options(fields)?)
            .map_err(anyhow_error)?;
    Ok(GenerationBatch::new(Output::SurfaceWorlds(batch)))
}

#[pyfunction]
#[pyo3(signature = (source, seeds, *, jobs=1, fields=None))]
fn vanilla_room_batch(
    source: PathBuf,
    seeds: &Bound<'_, PyAny>,
    jobs: usize,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let seeds = inputs(seeds, |entry| entry.extract::<BTreeMap<String, u32>>())?;
    let batch = worldgen_batch::try_vanilla_rooms(
        job_count(jobs)?,
        seeds,
        move || worldgen::read_vanilla_room(&source),
        options(fields)?,
    )
    .map_err(anyhow_error)?;
    Ok(GenerationBatch::new(Output::VanillaRooms(batch)))
}

enum Output {
    Rooms(worldgen_batch::NativeBatch),
    SurfaceWorlds(worldgen_batch::GenerationBatch<worldgen::VanillaShardMap>),
    VanillaRooms(worldgen_batch::GenerationBatch<worldgen::VanillaGeneration>),
    Stories(worldgen_batch::StoryBatch),
    Terrains(worldgen_batch::TerrainBatch),
}

#[pyclass(name = "GenerationBatch", module = "dst_server._native", frozen)]
struct GenerationBatch {
    stream: Arc<Mutex<Output>>,
    cancellation: worldgen_batch::CancellationToken,
}

impl GenerationBatch {
    fn new(output: Output) -> Self {
        let cancellation = match &output {
            Output::Rooms(rooms) => rooms.cancellation_token(),
            Output::VanillaRooms(rooms) => rooms.cancellation_token(),
            Output::SurfaceWorlds(worlds) => worlds.cancellation_token(),
            Output::Stories(stories) => stories.cancellation_token(),
            Output::Terrains(terrains) => terrains.cancellation_token(),
        };
        Self {
            stream: Arc::new(Mutex::new(output)),
            cancellation,
        }
    }
}

fn inputs<T: 'static>(
    source: &Bound<'_, PyAny>,
    extract: fn(&Bound<'_, PyAny>) -> PyResult<T>,
) -> PyResult<impl Iterator<Item = anyhow::Result<T>> + Send + 'static + use<T>> {
    let iterator = source.try_iter()?.unbind();
    let mut failed = false;
    Ok(std::iter::from_fn(move || {
        if failed {
            return None;
        }
        Python::attach(|py| {
            let item = iterator.bind(py).clone().next()?;
            Some(match item {
                Ok(item) => extract(&item)
                    .map_err(|error| anyhow::anyhow!("invalid generation input: {error}")),
                Err(error) => {
                    failed = true;
                    Err(anyhow::anyhow!("read generation inputs: {error}"))
                }
            })
        })
    }))
}

fn job_count(jobs: usize) -> PyResult<NonZeroUsize> {
    NonZeroUsize::new(jobs).ok_or_else(|| PyValueError::new_err("jobs must be positive"))
}

#[pyfunction]
#[pyo3(signature = (source, *, jobs=1, fields=None))]
fn native_batch(
    source: &Bound<'_, PyAny>,
    jobs: usize,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let inputs = inputs(source, |item| {
        Ok(item.extract::<PyRef<'_, Job>>()?.0.clone())
    })?;
    let batch = worldgen_batch::try_generate_many(job_count(jobs)?, inputs, options(fields)?);
    Ok(GenerationBatch::new(Output::Rooms(batch)))
}

#[pyfunction]
#[pyo3(signature = (seeds, *, jobs=1))]
fn story_batch(seeds: &Bound<'_, PyAny>, jobs: usize) -> PyResult<GenerationBatch> {
    let seeds = inputs(seeds, |item| item.extract::<u32>())?;
    let batch =
        worldgen_batch::try_surface_stories(job_count(jobs)?, seeds).map_err(anyhow_error)?;
    Ok(GenerationBatch::new(Output::Stories(batch)))
}

#[pyfunction]
#[pyo3(signature = (seeds, *, jobs=1, stage="connected", fields=None))]
fn terrain_batch(
    seeds: &Bound<'_, PyAny>,
    jobs: usize,
    stage: &str,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let seeds = inputs(seeds, |item| item.extract::<u32>())?;
    let batch = worldgen_batch::try_surface_terrains(
        job_count(jobs)?,
        seeds,
        parse(stage)?,
        options(fields)?,
    )
    .map_err(anyhow_error)?;
    Ok(GenerationBatch::new(Output::Terrains(batch)))
}

async fn next_result<T>(
    batch: &mut worldgen_batch::GenerationBatch<T>,
    encode: fn(Python<'_>, T) -> PyResult<Py<PyAny>>,
) -> PyResult<Option<(usize, Py<PyAny>)>> {
    let Some((index, result)) = batch.next().await else {
        return Ok(None);
    };
    Python::attach(|py| {
        let value = match result {
            Ok(value) => encode(py, value)?,
            Err(error) => anyhow_error(error).into_value(py).into_any(),
        };
        Ok(Some((index, value)))
    })
}

#[pymethods]
impl GenerationBatch {
    fn next<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let stream = self.stream.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            match &mut *stream.lock().await {
                Output::Rooms(rooms) => next_result(rooms, generation).await,
                Output::VanillaRooms(rooms) => next_result(rooms, generated_vanilla_room).await,
                Output::SurfaceWorlds(worlds) => next_result(worlds, vanilla_shard).await,
                Output::Stories(stories) => next_result(stories, object).await,
                Output::Terrains(terrains) => {
                    next_result(terrains, |py, map| {
                        Ok(Py::new(py, MapView::from(map))?.into_any())
                    })
                    .await
                }
            }
        })
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.cancellation.cancel();
        let stream = self.stream.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            match &mut *stream.lock().await {
                Output::Rooms(rooms) => rooms.close().await,
                Output::VanillaRooms(rooms) => rooms.close().await,
                Output::SurfaceWorlds(worlds) => worlds.close().await,
                Output::Stories(stories) => stories.close().await,
                Output::Terrains(terrains) => terrains.close().await,
            }
            Ok(())
        })
    }
}

#[pyfunction]
#[pyo3(signature = (seed, *, task_set="default", starting_variety="default"))]
fn choose_tasks(
    py: Python<'_>,
    seed: u32,
    task_set: &str,
    starting_variety: &str,
) -> PyResult<Py<PyAny>> {
    let (task_set, variety) = (parse(task_set)?, parse(starting_variety)?);
    object(
        py,
        worldgen::vanilla::choose_tasks(seed, task_set, variety).map_err(anyhow_error)?,
    )
}

#[pyfunction]
#[pyo3(signature = (seed, *, task_set="default", starting_variety="default"))]
fn choose_layouts(
    py: Python<'_>,
    seed: u32,
    task_set: &str,
    starting_variety: &str,
) -> PyResult<Py<PyAny>> {
    let (task_set, variety) = (parse(task_set)?, parse(starting_variety)?);
    object(
        py,
        worldgen::vanilla::choose_layouts(seed, task_set, variety).map_err(anyhow_error)?,
    )
}

/// Generate mainland and lunar region story graphs for a small vanilla surface without roads.
#[pyfunction]
fn surface_story<'py>(py: Python<'py>, seed: u32) -> PyResult<Bound<'py, PyAny>> {
    generated_data(py, move || worldgen::vanilla::story::surface_story(seed))
}

/// Generate the first room graph of a small vanilla cave.
#[pyfunction]
fn cave_story<'py>(py: Python<'py>, seed: u32) -> PyResult<Bound<'py, PyAny>> {
    generated_data(py, move || worldgen::vanilla::story::cave_story(seed))
}

/// Return the small surface's first road network in tile coordinates.
#[pyfunction]
fn surface_roads<'py>(py: Python<'py>, seed: u32) -> PyResult<Bound<'py, PyAny>> {
    generated_data(py, move || worldgen::vanilla::story::surface_roads(seed))
}

fn generated_data<T: Serialize + Send + 'static>(
    py: Python<'_>,
    generate: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> PyResult<Bound<'_, PyAny>> {
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        let value = blocking(generate).await?;
        Python::attach(|py| object(py, value))
    })
}

/// Compute both lunar bridges and the final site positions on a small vanilla surface without roads.
#[pyfunction]
fn surface_sites<'py>(py: Python<'py>, seed: u32) -> PyResult<Bound<'py, PyAny>> {
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        let sites = blocking(move || worldgen::surface_sites(seed)).await?;
        Python::attach(|py| to_python(py, sites))
    })
}

/// Generate one early terrain projection for a small vanilla surface without roads.
#[pyfunction]
#[pyo3(signature = (seed, *, stage="connected", fields=None))]
fn surface_terrain<'py>(
    py: Python<'py>,
    seed: u32,
    stage: &str,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    terrain_view(py, seed, stage, fields, worldgen::vanilla::surface_map)
}

/// Generate one early terrain projection of a small vanilla cave.
#[pyfunction]
#[pyo3(signature = (seed, *, stage="connected", fields=None))]
fn cave_terrain<'py>(
    py: Python<'py>,
    seed: u32,
    stage: &str,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    terrain_view(py, seed, stage, fields, worldgen::vanilla::cave_map)
}

fn terrain_view<'py>(
    py: Python<'py>,
    seed: u32,
    stage: &str,
    fields: Option<&Bound<'_, PyAny>>,
    project: fn(u32, worldgen::vanilla::TerrainStage, &MapFields) -> anyhow::Result<maps::MapView>,
) -> PyResult<Bound<'py, PyAny>> {
    let stage = parse(stage)?;
    let fields = options(fields)?;
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        blocking(move || project(seed, stage, &fields))
            .await
            .map(MapView::from)
    })
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<MapView>()?;
    module.add_class::<Job>()?;
    module.add_class::<GenerationBatch>()?;
    module.add_function(wrap_pyfunction!(native_batch, module)?)?;
    module.add_function(wrap_pyfunction!(story_batch, module)?)?;
    module.add_function(wrap_pyfunction!(terrain_batch, module)?)?;
    module.add_function(wrap_pyfunction!(start_surface, module)?)?;
    module.add_function(wrap_pyfunction!(start_vanilla, module)?)?;
    module.add_function(wrap_pyfunction!(vanilla_room_batch, module)?)?;
    module.add_function(wrap_pyfunction!(surface_world_batch, module)?)?;
    module.add_function(wrap_pyfunction!(read_map, module)?)?;
    module.add_function(wrap_pyfunction!(read_image_origin, module)?)?;
    module.add_function(wrap_pyfunction!(compare_generated, module)?)?;
    module.add_function(wrap_pyfunction!(refresh_maps, module)?)?;
    module.add_function(wrap_pyfunction!(export_map_snapshots, module)?)?;
    module.add_function(wrap_pyfunction!(choose_tasks, module)?)?;
    module.add_function(wrap_pyfunction!(surface_story, module)?)?;
    module.add_function(wrap_pyfunction!(cave_story, module)?)?;
    module.add_function(wrap_pyfunction!(surface_roads, module)?)?;
    module.add_function(wrap_pyfunction!(surface_sites, module)?)?;
    module.add_function(wrap_pyfunction!(surface_terrain, module)?)?;
    module.add_function(wrap_pyfunction!(cave_terrain, module)?)?;
    module.add_function(wrap_pyfunction!(choose_layouts, module)?)?;
    Ok(())
}

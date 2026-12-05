//! Python handles own maps independently of any server process or job directory.

use std::{
    collections::BTreeMap, future::Future, num::NonZeroUsize, path::PathBuf, pin::Pin, sync::Arc,
    time::Duration,
};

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

use crate::{
    PyBytesBuf, PyJson, anyhow_error, archive::ImportedCluster, deserialize_py, register_module,
    spawn_blocking as blocking, to_python,
};

fn options<T: Default + DeserializeOwned>(value: Option<&Bound<'_, PyAny>>) -> PyResult<T> {
    let Some(obj) = value else {
        return Ok(T::default());
    };
    if let Ok(bytes) = obj.cast::<PyBytes>() {
        return serde_json::from_slice(bytes.as_bytes())
            .map_err(|e| PyValueError::new_err(e.to_string()));
    }
    deserialize_py(obj)
}

fn object<'py>(py: Python<'py>, value: impl Serialize) -> PyResult<Bound<'py, PyAny>> {
    to_python(
        py,
        serde_json::to_value(value).map_err(|e| PyValueError::new_err(e.to_string()))?,
    )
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

async fn with_bytes<T: Send + 'static>(
    bytes: Py<PyBytes>,
    read: impl FnOnce(&[u8]) -> anyhow::Result<T> + Send + 'static,
) -> PyResult<T> {
    blocking(move || {
        Python::attach(|py| {
            let data = bytes.bind(py).as_bytes();
            py.detach(|| read(data))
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
            blocking(move || encode(&map)).await.map(PyBytesBuf)
        })
    }

    fn json_layer(&self, layer: &Layer<serde_json::Value>, name: &str) -> PyResult<Option<PyJson>> {
        Ok(selected(Some(layer), name)?.cloned().map(PyJson))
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
    fn origin(&self) -> PyResult<PyJson> {
        PyJson::serialize(&self.0.origin)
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
    fn roads(&self) -> PyResult<Option<BTreeMap<u32, PyJson>>> {
        selected(Some(&self.0.roads), "roads")?
            .map(|roads| {
                roads
                    .iter()
                    .map(|(&id, road)| Ok((id, PyJson::serialize(road)?)))
                    .collect()
            })
            .transpose()
    }

    #[getter]
    fn topology(&self) -> PyResult<Option<PyJson>> {
        self.json_layer(&self.0.topology, "topology")
    }

    #[getter]
    fn adjacency(&self) -> PyResult<Option<PyJson>> {
        self.json_layer(&self.0.adjacency, "adjacency")
    }

    /// Read one selected auxiliary grid as little-endian u16 bytes. A missing grid returns None.
    fn grid<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Option<Bound<'py, PyBytes>>> {
        Ok(
            selected(self.0.grids.get(&parse::<GridLayer>(name)?), name)?
                .map(|values| PyBytes::new(py, &maps::grid_bytes(values))),
        )
    }

    /// Positions and references for one selected prefab. An available group with no instances is empty.
    fn entities(&self, prefab: &str) -> PyResult<Option<PyJson>> {
        selected(self.0.entities.get(prefab), prefab)?
            .map(PyJson::serialize)
            .transpose()
    }

    /// Serialize the map for storage or transfer.
    fn to_cbor<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.encode(py, maps::MapView::to_cbor)
    }

    #[staticmethod]
    fn from_cbor(py: Python<'_>, data: Py<PyBytes>) -> PyResult<Bound<'_, PyAny>> {
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            with_bytes(data, maps::MapView::from_cbor)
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
            Ok(PyBytesBuf(image))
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
            PyJson::serialize(blocking(move || left.compare(&right, &fields)).await?)
        })
    }

    fn compare_terrain_region<'py>(
        &self,
        py: Python<'py>,
        other: &Self,
        region: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let region: maps::TerrainRegion = deserialize_py(region)?;
        let (left, right) = (self.0.clone(), other.0.clone());
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            PyJson::serialize(blocking(move || left.compare_terrain_region(&right, &region)).await?)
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
            Self::Imported(_) => anyhow::bail!("expected file bytes or a file path"),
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
        let origin = match source {
            MapInput::Path(path) => blocking(move || maps::read_image_origin(&path)).await?,
            MapInput::World(bytes) => with_bytes(bytes, maps::ImageOrigin::read).await?,
            MapInput::Imported(_) => {
                return Err(PyValueError::new_err("expected an image file or its bytes"));
            }
        };
        PyJson::serialize(origin)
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
        PyJson::serialize(result)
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
                with_bytes(bytes, move |data| maps::decode(data, &fields)).await?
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
    let selected: Vec<maps::SnapshotRef> = deserialize_py(selected)?;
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
        data.set_item("map", MapView::from(shard.map))?;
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

fn json_item<T: Serialize>(py: Python<'_>, value: T) -> PyResult<Py<PyAny>> {
    Ok(object(py, value)?.unbind())
}

fn map_item(py: Python<'_>, map: maps::MapView) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, MapView::from(map))?.into_any())
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type BatchNext = PyResult<Option<(usize, Py<PyAny>)>>;

trait BatchInner: Send {
    fn next(&mut self) -> BoxFuture<'_, BatchNext>;
    fn close(&mut self) -> BoxFuture<'_, ()>;
}

struct TypedBatch<T> {
    batch: worldgen_batch::GenerationBatch<T>,
    encode: fn(Python<'_>, T) -> PyResult<Py<PyAny>>,
}

impl<T: Send + 'static> BatchInner for TypedBatch<T> {
    fn next(&mut self) -> BoxFuture<'_, BatchNext> {
        Box::pin(async move {
            let Some((index, result)) = self.batch.next().await else {
                return Ok(None);
            };
            Python::attach(|py| {
                let value = match result {
                    Ok(value) => (self.encode)(py, value)?,
                    Err(error) => anyhow_error(error).into_value(py).into_any(),
                };
                Ok(Some((index, value)))
            })
        })
    }

    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(self.batch.close())
    }
}

#[pyclass(name = "GenerationBatch", module = "dst_server._native", frozen)]
struct GenerationBatch {
    stream: Arc<Mutex<Box<dyn BatchInner>>>,
    cancellation: worldgen_batch::CancellationToken,
}

impl GenerationBatch {
    fn new<T: Send + 'static>(
        batch: worldgen_batch::GenerationBatch<T>,
        encode: fn(Python<'_>, T) -> PyResult<Py<PyAny>>,
    ) -> Self {
        let cancellation = batch.cancellation_token();
        Self {
            stream: Arc::new(Mutex::new(Box::new(TypedBatch { batch, encode }))),
            cancellation,
        }
    }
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
    Ok(GenerationBatch::new(job, generated_vanilla_room))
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
    Ok(GenerationBatch::new(job, vanilla_shard))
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
    Ok(GenerationBatch::new(batch, vanilla_shard))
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
    Ok(GenerationBatch::new(batch, generated_vanilla_room))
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
    Ok(GenerationBatch::new(batch, generation))
}

#[pyfunction]
#[pyo3(signature = (seeds, *, jobs=1))]
fn story_batch(seeds: &Bound<'_, PyAny>, jobs: usize) -> PyResult<GenerationBatch> {
    let seeds = inputs(seeds, |item| item.extract::<u32>())?;
    let batch =
        worldgen_batch::try_surface_stories(job_count(jobs)?, seeds).map_err(anyhow_error)?;
    Ok(GenerationBatch::new(batch, json_item))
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
    Ok(GenerationBatch::new(batch, map_item))
}

#[pymethods]
impl GenerationBatch {
    fn next<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let stream = self.stream.clone();
        pyo3_async_runtimes::tokio::future_into_py(
            py,
            async move { stream.lock().await.next().await },
        )
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.cancellation.cancel();
        let stream = self.stream.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            stream.lock().await.close().await;
            Ok(())
        })
    }
}

fn choose_vanilla<T: Serialize>(
    seed: u32,
    task_set: &str,
    starting_variety: &str,
    choose: fn(
        u32,
        worldgen::vanilla::TaskSet,
        worldgen::vanilla::StartingVariety,
    ) -> anyhow::Result<T>,
) -> PyResult<PyJson> {
    let (task_set, variety) = (parse(task_set)?, parse(starting_variety)?);
    PyJson::serialize(choose(seed, task_set, variety).map_err(anyhow_error)?)
}

#[pyfunction]
#[pyo3(signature = (seed, *, task_set="default", starting_variety="default"))]
fn choose_tasks(seed: u32, task_set: &str, starting_variety: &str) -> PyResult<PyJson> {
    choose_vanilla(
        seed,
        task_set,
        starting_variety,
        worldgen::vanilla::choose_tasks,
    )
}

#[pyfunction]
#[pyo3(signature = (seed, *, task_set="default", starting_variety="default"))]
fn choose_layouts(seed: u32, task_set: &str, starting_variety: &str) -> PyResult<PyJson> {
    choose_vanilla(
        seed,
        task_set,
        starting_variety,
        worldgen::vanilla::choose_layouts,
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

/// Compute both lunar bridges and the final site positions on a small vanilla surface without roads.
#[pyfunction]
fn surface_sites<'py>(py: Python<'py>, seed: u32) -> PyResult<Bound<'py, PyAny>> {
    generated_data(py, move || worldgen::surface_sites(seed))
}

fn generated_data<T: Serialize + Send + 'static>(
    py: Python<'_>,
    generate: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> PyResult<Bound<'_, PyAny>> {
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        PyJson::serialize(blocking(generate).await?)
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
    register_module! {
        module;
        classes: [MapView, Job, GenerationBatch];
        functions: [
            native_batch,
            story_batch,
            terrain_batch,
            start_surface,
            start_vanilla,
            vanilla_room_batch,
            surface_world_batch,
            read_map,
            read_image_origin,
            compare_generated,
            refresh_maps,
            export_map_snapshots,
            choose_tasks,
            surface_story,
            cave_story,
            surface_roads,
            surface_sites,
            surface_terrain,
            cave_terrain,
            choose_layouts,
        ];
    }
}

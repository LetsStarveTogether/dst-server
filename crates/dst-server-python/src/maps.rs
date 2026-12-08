//! Python handles own maps independently of any server process or job directory.

use std::{
    borrow::Cow,
    collections::BTreeMap,
    future::Future,
    num::NonZeroUsize,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use dst_server::{
    maps::{self, GridLayer, Layer, MapFields, RenderOptions},
    worldgen::{self, NativeGeneration},
    worldgen_batch,
};
use pyo3::{
    exceptions::{PyException, PyRuntimeError, PyTypeError, PyValueError},
    prelude::*,
    pybacked::PyBackedBytes,
    types::{PyBool, PyBytes, PyDict, PyIterator, PyMapping},
};
use pyo3_async_runtimes::tokio::future_into_py;
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::{
    PyJson, anyhow_error, archive::ImportedCluster, deserialize_py, spawn_blocking as blocking,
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

fn parse<T: DeserializeOwned>(value: &str) -> PyResult<T> {
    serde_json::from_value(value.into()).map_err(|e| PyValueError::new_err(e.to_string()))
}

fn duration(seconds: f64) -> PyResult<Duration> {
    dst_server::model::positive_duration("timeout", seconds)
        .map_err(|error| PyValueError::new_err(error.message))
}

fn extract_seed(value: &Bound<'_, PyAny>) -> PyResult<u32> {
    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err("seed must be an integer, got bool"));
    }
    value.extract()
}

fn shard_seeds(value: &Bound<'_, PyAny>) -> PyResult<BTreeMap<String, u32>> {
    let seeds = value.cast::<PyMapping>()?;
    let mut result = BTreeMap::new();
    for key in seeds.try_iter()? {
        let key = key?;
        result.insert(key.extract()?, extract_seed(&seeds.get_item(&key)?)?);
    }
    Ok(result)
}

fn blocking_json<T: Serialize + Send + 'static>(
    py: Python<'_>,
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> PyResult<Bound<'_, PyAny>> {
    future_into_py(py, async move { PyJson::serialize(blocking(work).await?) })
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

#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct MapView(Arc<maps::MapView>);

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
        future_into_py(py, blocking(move || encode(&map)))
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
    fn topology(&self) -> PyResult<Option<PyJson<&serde_json::Value>>> {
        Ok(selected(Some(&self.0.topology), "topology")?.map(PyJson))
    }

    #[getter]
    fn adjacency(&self) -> PyResult<Option<PyJson<&serde_json::Value>>> {
        Ok(selected(Some(&self.0.adjacency), "adjacency")?.map(PyJson))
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
    fn from_cbor<'py>(py: Python<'py>, data: Bound<'_, PyBytes>) -> PyResult<Bound<'py, PyAny>> {
        let data = PyBackedBytes::from(data);
        future_into_py(
            py,
            blocking(move || maps::MapView::from_cbor(&data).map(MapView::from)),
        )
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
        enum Input {
            Default,
            Bytes(PyBackedBytes),
            Mapping(serde_json::Value),
        }
        let format = format.parse().map_err(anyhow_error)?;
        let options = match options {
            None => Input::Default,
            Some(value) => match value.cast::<PyBytes>() {
                Ok(bytes) => Input::Bytes(bytes.clone().into()),
                Err(_) => {
                    // A preview may include every cell and a complete u16 palette.
                    let limit = self.0.tiles.len() + usize::from(u16::MAX) + 32;
                    Input::Mapping(crate::read_json_fields(
                        value,
                        0,
                        &mut 0,
                        limit,
                        crate::JsonInput::IntegerKeys,
                    )?)
                }
            },
        };
        let map = self.0.clone();
        future_into_py(
            py,
            blocking(move || {
                let settings = match options {
                    Input::Default => RenderOptions::default(),
                    Input::Bytes(bytes) => serde_json::from_slice(&bytes)?,
                    Input::Mapping(value) => serde_json::from_value(value)?,
                };
                map.render(format, &settings)
            }),
        )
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
        blocking_json(py, move || left.compare(&right, &fields))
    }

    fn compare_terrain_region<'py>(
        &self,
        py: Python<'py>,
        other: &Self,
        region: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let region: maps::TerrainRegion = deserialize_py(region)?;
        let (left, right) = (self.0.clone(), other.0.clone());
        blocking_json(py, move || left.compare_terrain_region(&right, &region))
    }
}

enum MapInput {
    Path(PathBuf),
    Imported(Arc<dst_server::archive::ImportedCluster>),
    World(PyBackedBytes),
}

impl MapInput {
    fn from_python(source: &Bound<'_, PyAny>) -> PyResult<Self> {
        if let Ok(archive) = source.extract::<PyRef<'_, ImportedCluster>>() {
            Ok(Self::Imported(archive.inner.clone()))
        } else if let Ok(bytes) = source.cast::<PyBytes>() {
            Ok(Self::World(bytes.clone().into()))
        } else {
            Ok(Self::Path(source.extract()?))
        }
    }

    fn world_bytes(&self) -> anyhow::Result<Cow<'_, [u8]>> {
        match self {
            Self::Path(path) => maps::read_world_bytes(path).map(Cow::Owned),
            Self::World(bytes) => Ok(Cow::Borrowed(bytes)),
            Self::Imported(_) => anyhow::bail!("expected file bytes or a file path"),
        }
    }
}

#[pyfunction]
pub(super) fn read_image_origin<'py>(
    py: Python<'py>,
    source: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let source = MapInput::from_python(source)?;
    blocking_json(py, move || match source {
        MapInput::Path(path) => maps::read_image_origin(&path),
        MapInput::World(bytes) => maps::ImageOrigin::read(&bytes),
        MapInput::Imported(_) => anyhow::bail!("expected an image file or its bytes"),
    })
}

#[pyfunction]
pub(super) fn compare_generated<'py>(
    py: Python<'py>,
    left: &Bound<'_, PyAny>,
    right: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let left = MapInput::from_python(left)?;
    let right = MapInput::from_python(right)?;
    blocking_json(py, move || {
        maps::compare_generated(&left.world_bytes()?, &right.world_bytes()?)
    })
}

#[pyfunction]
#[pyo3(signature = (source, *, shard=None, snapshot=None, fields=None))]
pub(super) fn read_map<'py>(
    py: Python<'py>,
    source: &Bound<'_, PyAny>,
    shard: Option<String>,
    snapshot: Option<u64>,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let fields: MapFields = options(fields)?;
    let source = MapInput::from_python(source)?;
    future_into_py(py, async move {
        let map = match source {
            MapInput::Path(path) => maps::read_path(path, shard, snapshot, fields)
                .await
                .map_err(anyhow_error)?,
            MapInput::Imported(archive) => {
                let shard = shard.ok_or_else(|| {
                    PyValueError::new_err("reading a cluster archive requires a shard")
                })?;
                blocking(move || maps::read_imported(&archive, &shard, snapshot, &fields)).await?
            }
            MapInput::World(bytes) => {
                if shard.is_some() || snapshot.is_some() {
                    return Err(PyValueError::new_err(
                        "a standalone world file does not select a shard or snapshot",
                    ));
                }
                blocking(move || maps::decode(&bytes, &fields)).await?
            }
        };
        Ok(MapView::from(map))
    })
}

#[pyfunction]
#[pyo3(signature = (room, *, fields=None, timeout=120.0, snapshots=None))]
pub(super) fn refresh_maps<'py>(
    py: Python<'py>,
    room: PathBuf,
    fields: Option<&Bound<'_, PyAny>>,
    timeout: f64,
    snapshots: Option<PathBuf>,
) -> PyResult<Bound<'py, PyAny>> {
    let fields = options(fields)?;
    let timeout = duration(timeout)?;
    future_into_py(py, async move {
        let saved = maps::refresh_room(room, fields, timeout, snapshots.as_deref())
            .await
            .map_err(anyhow_error)?;
        Ok(saved
            .into_iter()
            .map(|(name, map)| (name, MapView::from(map)))
            .collect::<BTreeMap<_, _>>())
    })
}

#[pyclass(name = "NativeJob", module = "dst_server._native", frozen)]
pub(super) struct Job(worldgen::NativeJob);

#[pyfunction]
pub(super) fn start_export(
    room: PathBuf,
    selected: &Bound<'_, PyAny>,
    destination: PathBuf,
) -> PyResult<GenerationBatch> {
    let selected: Vec<maps::SnapshotRef> = deserialize_py(selected)?;
    let job = worldgen_batch::GenerationBatch::single(move |cancel| {
        maps::export_snapshots(
            &dst_server::files::RoomReader::open(room)?,
            &selected,
            &destination,
            &cancel,
        )
    });
    Ok(GenerationBatch::new(job, |py, ()| Ok(py.None())))
}

#[pymethods]
impl Job {
    #[new]
    #[pyo3(signature = (source, install, *, seeds=None, stage="after_startup", timeout=900.0, snapshots=None, playable=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        source: PathBuf,
        install: PathBuf,
        seeds: Option<&Bound<'_, PyAny>>,
        stage: &str,
        timeout: f64,
        snapshots: Option<PathBuf>,
        playable: Option<PathBuf>,
    ) -> PyResult<Self> {
        let mut job = worldgen::NativeJob::new(source, install);
        job.seeds = seeds.map(shard_seeds).transpose()?.unwrap_or_default();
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
        let data = PyJson::serialize(shard.capture)?.into_pyobject(py)?;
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
    Ok(PyJson::serialize(value)?.into_pyobject(py)?.unbind())
}

fn map_item(py: Python<'_>, map: maps::MapView) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, MapView::from(map))?.into_any())
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type BatchNext = PyResult<Option<(usize, Py<PyAny>)>>;

trait BatchInner: Send {
    fn admit(&mut self);
    fn next(&mut self) -> BoxFuture<'_, BatchNext>;
    fn acknowledge(&mut self);
    fn close(&mut self) -> BoxFuture<'_, dst_server::model::Result<()>>;
}

struct TypedBatch<T> {
    batch: worldgen_batch::GenerationBatch<T>,
    encode: fn(Python<'_>, T) -> PyResult<Py<PyAny>>,
}

impl<T: Send + 'static> BatchInner for TypedBatch<T> {
    fn admit(&mut self) {
        self.batch.admit();
    }

    fn next(&mut self) -> BoxFuture<'_, BatchNext> {
        Box::pin(async move {
            let Some((index, result)) = self.batch.next_unacked().await else {
                return Ok(None);
            };
            Python::attach(|py| {
                let value = match result {
                    Ok(value) => (self.encode)(py, value)?,
                    Err(error) => {
                        let error = error.downcast::<PyErr>().unwrap_or_else(anyhow_error);
                        if !error.is_instance_of::<PyException>(py) {
                            return Err(error);
                        }
                        error.into_value(py).into_any()
                    }
                };
                Ok(Some((index, value)))
            })
        })
    }

    fn acknowledge(&mut self) {
        self.batch.acknowledge();
    }

    fn close(&mut self) -> BoxFuture<'_, dst_server::model::Result<()>> {
        Box::pin(self.batch.close())
    }
}

#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct GenerationBatch {
    stream: Arc<Mutex<Box<dyn BatchInner>>>,
    source: Option<Source>,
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
            source: None,
            cancellation,
        }
    }

    fn with_source(mut self, source: Source) -> Self {
        self.source = Some(source);
        self
    }

    fn try_stream(&self) -> PyResult<OwnedMutexGuard<Box<dyn BatchInner>>> {
        self.stream
            .clone()
            .try_lock_owned()
            .map_err(|_| PyRuntimeError::new_err("generation batch already in use"))
    }
}

#[pyfunction]
#[pyo3(signature = (source, *, seeds=None, snapshots=None, playable=None, fields=None))]
pub(super) fn start_vanilla(
    source: PathBuf,
    seeds: Option<&Bound<'_, PyAny>>,
    snapshots: Option<PathBuf>,
    playable: Option<PathBuf>,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let seeds = seeds.map(shard_seeds).transpose()?.unwrap_or_default();
    let fields = options(fields)?;
    let job = worldgen_batch::GenerationBatch::single(move |cancel| {
        let source = worldgen::read_vanilla_room(&source)?;
        worldgen::generate_vanilla(
            &source,
            &seeds,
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
pub(super) fn start_surface(
    #[pyo3(from_py_with = extract_seed)] seed: u32,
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
            .map(worldgen::read_vanilla_room)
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
pub(super) fn surface_world_batch(
    seeds: &Bound<'_, PyAny>,
    jobs: usize,
    source: Option<PathBuf>,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let (state, seeds) = inputs(seeds, extract_seed)?;
    let batch =
        worldgen_batch::try_surface_worlds(job_count(jobs)?, seeds, source, options(fields)?);
    Ok(GenerationBatch::new(batch, vanilla_shard).with_source(state))
}

#[pyfunction]
#[pyo3(signature = (source, seeds, *, jobs=1, fields=None))]
pub(super) fn vanilla_room_batch(
    source: PathBuf,
    seeds: &Bound<'_, PyAny>,
    jobs: usize,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let (state, seeds) = inputs(seeds, shard_seeds)?;
    let batch = worldgen_batch::try_vanilla_rooms(
        job_count(jobs)?,
        seeds,
        move || worldgen::read_vanilla_room(&source),
        options(fields)?,
    );
    Ok(GenerationBatch::new(batch, generated_vanilla_room).with_source(state))
}

// Only the Python caller pulls and releases the iterator. A background job never owns it.
type Source = Arc<StdMutex<Input>>;

#[derive(Default)]
struct Input {
    iter: Option<Py<PyIterator>>,
    close_generator: bool,
    interrupt: Option<PyErr>,
}

fn inputs<T: 'static>(
    source: &Bound<'_, PyAny>,
    extract: fn(&Bound<'_, PyAny>) -> PyResult<T>,
) -> PyResult<(
    Source,
    impl Iterator<Item = anyhow::Result<T>> + Send + 'static + use<T>,
)> {
    let iter = source.try_iter()?;
    let generator = source.py().import("types")?.getattr("GeneratorType")?;
    let mut check_generator = iter.is_exact_instance(&generator);
    let state = Arc::new(StdMutex::new(Input {
        iter: Some(iter.unbind()),
        ..Input::default()
    }));
    let next = state.clone();
    let items = std::iter::from_fn(move || {
        Python::attach(|py| {
            // Release the lock before invoking user code or running a generator finalizer.
            let mut iter = next.lock().unwrap().iter.take()?.into_bound(py);
            // The caller may have started the generator since constructing the batch.
            if std::mem::take(&mut check_generator) {
                match iter.getattr("gi_suspended").and_then(|v| v.is_truthy()) {
                    Ok(suspended) => next.lock().unwrap().close_generator = !suspended,
                    Err(error) => return Some(Err(error.into())),
                }
            }
            let item = iter.next()?;
            let more = item.is_ok();
            let result = item.and_then(|item| extract(&item));
            let mut state = next.lock().unwrap();
            if more {
                state.iter = Some(iter.unbind());
            }
            if let Err(error) = &result
                && !error.is_instance_of::<PyException>(py)
            {
                state.interrupt = Some(error.clone_ref(py));
                return None;
            }
            Some(result.map_err(anyhow::Error::from))
        })
    });
    Ok((state, items))
}

fn job_count(jobs: usize) -> PyResult<NonZeroUsize> {
    NonZeroUsize::new(jobs).ok_or_else(|| PyValueError::new_err("jobs must be positive"))
}

#[pyfunction]
#[pyo3(signature = (source, *, jobs=1, fields=None))]
pub(super) fn native_batch(
    source: &Bound<'_, PyAny>,
    jobs: usize,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let (state, inputs) = inputs(source, |item| {
        Ok(item.extract::<PyRef<'_, Job>>()?.0.clone())
    })?;
    let batch = worldgen_batch::try_generate_many(job_count(jobs)?, inputs, options(fields)?);
    Ok(GenerationBatch::new(batch, generation).with_source(state))
}

#[pyfunction]
#[pyo3(signature = (seeds, *, jobs=1))]
pub(super) fn story_batch(seeds: &Bound<'_, PyAny>, jobs: usize) -> PyResult<GenerationBatch> {
    let (state, seeds) = inputs(seeds, extract_seed)?;
    let batch = worldgen_batch::try_surface_stories(job_count(jobs)?, seeds);
    Ok(GenerationBatch::new(batch, json_item).with_source(state))
}

#[pyfunction]
#[pyo3(signature = (seeds, *, jobs=1, stage="connected", fields=None))]
pub(super) fn terrain_batch(
    seeds: &Bound<'_, PyAny>,
    jobs: usize,
    stage: &str,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let (state, seeds) = inputs(seeds, extract_seed)?;
    let batch = worldgen_batch::try_surface_terrains(
        job_count(jobs)?,
        seeds,
        parse(stage)?,
        options(fields)?,
    );
    Ok(GenerationBatch::new(batch, map_item).with_source(state))
}

#[pymethods]
impl GenerationBatch {
    fn next<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let mut stream = self.try_stream()?;
        // Python iterators and __index__ can depend on thread-local state and contextvars.
        let _runtime = pyo3_async_runtimes::tokio::get_runtime().enter();
        stream.admit();
        if let Some(source) = &self.source
            && let Some(error) = source.lock().unwrap().interrupt.take()
        {
            self.cancellation.cancel();
            return Err(error);
        }
        future_into_py(py, async move { stream.next().await })
    }

    fn acknowledge(&self) -> PyResult<()> {
        self.try_stream()?.acknowledge();
        Ok(())
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.cancellation.cancel();
        let mut input_close = Ok(());
        if let Some(source) = &self.source {
            let input = std::mem::take(&mut *source.lock().unwrap());
            if input.close_generator
                && let Some(iter) = input.iter
            {
                // Run finally in the same Python context as next, even with other references.
                input_close = iter.bind(py).call_method0("close").map(drop);
            }
        }
        let stream = self.stream.clone();
        future_into_py(py, async move {
            stream.lock().await.close().await.map_err(crate::py_error)?;
            input_close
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
pub(super) fn choose_tasks(
    #[pyo3(from_py_with = extract_seed)] seed: u32,
    task_set: &str,
    starting_variety: &str,
) -> PyResult<PyJson> {
    choose_vanilla(
        seed,
        task_set,
        starting_variety,
        worldgen::vanilla::choose_tasks,
    )
}

#[pyfunction]
#[pyo3(signature = (seed, *, task_set="default", starting_variety="default"))]
pub(super) fn choose_layouts(
    #[pyo3(from_py_with = extract_seed)] seed: u32,
    task_set: &str,
    starting_variety: &str,
) -> PyResult<PyJson> {
    choose_vanilla(
        seed,
        task_set,
        starting_variety,
        worldgen::vanilla::choose_layouts,
    )
}

/// Generate mainland and lunar region story graphs for a small vanilla surface without roads.
#[pyfunction]
pub(super) fn surface_story<'py>(
    py: Python<'py>,
    #[pyo3(from_py_with = extract_seed)] seed: u32,
) -> PyResult<Bound<'py, PyAny>> {
    blocking_json(py, move || worldgen::vanilla::story::surface_story(seed))
}

/// Generate the first room graph of a small vanilla cave.
#[pyfunction]
pub(super) fn cave_story<'py>(
    py: Python<'py>,
    #[pyo3(from_py_with = extract_seed)] seed: u32,
) -> PyResult<Bound<'py, PyAny>> {
    blocking_json(py, move || worldgen::vanilla::story::cave_story(seed))
}

/// Return the small surface's first road network in tile coordinates.
#[pyfunction]
pub(super) fn surface_roads(#[pyo3(from_py_with = extract_seed)] seed: u32) -> GenerationBatch {
    let batch = worldgen_batch::GenerationBatch::preview(move |check| {
        worldgen::vanilla::surface_roads_checked(seed, check)
    });
    GenerationBatch::new(batch, json_item)
}

/// Compute both lunar bridges and the final site positions on a small vanilla surface without roads.
#[pyfunction]
pub(super) fn surface_sites(#[pyo3(from_py_with = extract_seed)] seed: u32) -> GenerationBatch {
    let batch =
        worldgen_batch::GenerationBatch::preview(move |check| worldgen::surface_sites(seed, check));
    GenerationBatch::new(batch, json_item)
}

#[pyfunction]
#[pyo3(signature = (seed, *, cave, stage="connected", fields=None))]
pub(super) fn terrain(
    #[pyo3(from_py_with = extract_seed)] seed: u32,
    cave: bool,
    stage: &str,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let stage = parse(stage)?;
    let fields = options(fields)?;
    let batch = worldgen_batch::GenerationBatch::preview(move |check| {
        if cave {
            worldgen::vanilla::cave_map_checked(seed, stage, &fields, check)
        } else {
            worldgen::vanilla::surface_map_checked(seed, stage, &fields, check)
        }
    });
    Ok(GenerationBatch::new(batch, map_item))
}

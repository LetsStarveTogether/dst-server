//! Python handles own maps independently of any server process or job directory.

mod migrations;
mod spatial;

pub(crate) use migrations::map_migrations;
pub(crate) use spatial::{Component, DistanceField, LocationScore, Region, Square};

use std::{
    borrow::Cow,
    collections::BTreeMap,
    future::Future,
    num::NonZeroUsize,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex},
    task::{Context, Poll, Waker},
    time::Duration,
};

use dst_server::{
    maps::{self, Engine, GenerateOptions, GridLayer, Layer, MapFields, RawMapView, RenderOptions},
    runtime::{worldgen, worldgen_batch},
    saves::SnapshotRef,
};
use pyo3::{
    exceptions::{PyException, PyRuntimeError},
    prelude::*,
    pybacked::PyBackedBytes,
    types::{PyBytes, PyDict, PyIterator, PyMapping},
};
use pyo3_async_runtimes::tokio::future_into_py;
use serde::Serialize;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::{
    PyJson, anyhow_error, archive::ImportedCluster, bounded_int, deserialize_py,
    invalid_argument as invalid, parse_enum as parse, positive_duration, py_error, saves::Save,
    settings::Configuration, spawn_blocking as blocking,
};

pub(crate) fn options(value: Option<&Bound<'_, PyAny>>) -> PyResult<MapFields> {
    Ok(value.map(deserialize_py).transpose()?.unwrap_or_default())
}

pub(crate) fn snapshot(value: Option<&Bound<'_, PyAny>>) -> PyResult<Option<u64>> {
    value
        .map(|v| {
            bounded_int(
                v,
                1,
                u32::MAX.into(),
                "snapshot must be a positive 32-bit integer",
            )
        })
        .transpose()
}

fn extract_seed(value: &Bound<'_, PyAny>) -> PyResult<u32> {
    bounded_int(
        value,
        0,
        u32::MAX.into(),
        "seed must be an unsigned 32-bit integer",
    )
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
        Some(Layer::NotRequested) | None => Err(invalid(format!(
            "{name:?} was not requested when reading the map"
        ))),
    }
}

type Point = (f64, f64);
type Tile = (u32, u32);

fn query_error(error: anyhow::Error) -> PyErr {
    invalid(format!("{error:#}"))
}

#[pyfunction]
#[pyo3(name = "distance")]
pub(super) fn map_distance(a: Point, b: Point) -> f64 {
    maps::distance(a.into(), b.into())
}

#[derive(FromPyObject)]
enum Points {
    Sites(String),
    Positions(Vec<Point>),
}

#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct MapView(Arc<maps::MapView>);

impl From<RawMapView> for MapView {
    fn from(value: RawMapView) -> Self {
        Self(Arc::new(value.into()))
    }
}

impl From<maps::MapView> for MapView {
    fn from(value: maps::MapView) -> Self {
        Self(Arc::new(value))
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
    fn tile_names(&self) -> &BTreeMap<u16, String> {
        &self.0.tile_names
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

    fn world_to_tile(&self, point: Point) -> PyResult<Tile> {
        let grid = self.0.grid_shape().map_err(query_error)?;
        grid.world_to_tile(point.into())
            .map(Into::into)
            .map_err(query_error)
    }

    fn tile_to_world(&self, tile: Tile) -> PyResult<Point> {
        let grid = self.0.grid_shape().map_err(query_error)?;
        grid.tile_to_world(tile.into())
            .map(Into::into)
            .map_err(query_error)
    }

    fn tile_at(&self, point: Point) -> PyResult<u16> {
        self.0.tile_at(point.into()).map_err(query_error)
    }

    fn land(&self, py: Python<'_>) -> PyResult<Region> {
        Region::compute(py, || self.0.land())
    }

    fn ocean(&self, py: Python<'_>) -> PyResult<Region> {
        Region::compute(py, || self.0.ocean())
    }

    fn terrain(&self, py: Python<'_>, names: Vec<String>) -> PyResult<Region> {
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        Region::compute(py, || self.0.terrain(&names))
    }

    fn points(&self, py: Python<'_>, points: Points) -> PyResult<Region> {
        Region::compute(py, || {
            let points = match points {
                Points::Sites(name) => self.0.sites(&name)?,
                Points::Positions(points) => points.into_iter().map(Into::into).collect(),
            };
            self.0.points(&points)
        })
    }

    fn road_region(&self, py: Python<'_>) -> PyResult<Region> {
        Region::compute(py, || self.0.road_region())
    }

    fn rooms(&self, py: Python<'_>) -> PyResult<PyJson> {
        py.detach(|| PyJson::serialize(self.0.rooms().map_err(query_error)?))
    }

    fn room_at(&self, point: Point) -> PyResult<PyJson> {
        PyJson::serialize(self.0.room_at(point.into()).map_err(query_error)?)
    }

    fn room_region(&self, py: Python<'_>, ids: Vec<u16>) -> PyResult<Region> {
        Region::compute(py, || self.0.room_region(&ids))
    }

    fn sites(&self, name: &str) -> PyResult<Vec<Point>> {
        Ok(self
            .0
            .sites(name)
            .map_err(query_error)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    fn passages(&self, name: &str) -> PyResult<Vec<(Point, Point)>> {
        Ok(self
            .0
            .passages(name)
            .map_err(query_error)?
            .into_iter()
            .map(|[a, b]| (a.into(), b.into()))
            .collect())
    }

    fn nearest(&self, py: Python<'_>, a: &str, b: &str) -> PyResult<PyJson> {
        PyJson::serialize(py.detach(|| self.0.nearest(a, b)).map_err(query_error)?)
    }

    fn entities(&self, py: Python<'_>, prefab: &str) -> PyResult<PyJson> {
        let entities = self.0.entities(prefab).map_err(query_error)?;
        py.detach(|| PyJson::serialize(entities))
    }

    #[pyo3(signature = (prefab, *, within=None))]
    fn count(&self, py: Python<'_>, prefab: &str, within: Option<&Region>) -> PyResult<usize> {
        match within {
            Some(region) => py.detach(|| self.0.count_in(prefab, &region.0)),
            None => self.0.count(prefab),
        }
        .map_err(query_error)
    }

    fn near(&self, py: Python<'_>, a: &str, b: &str, radius: f64) -> PyResult<bool> {
        py.detach(|| self.0.near(a, b, radius)).map_err(query_error)
    }

    fn count_within(
        &self,
        py: Python<'_>,
        center: Point,
        prefab: &str,
        radius: f64,
    ) -> PyResult<usize> {
        py.detach(|| {
            self.0
                .count_within(maps::Point::from(center), prefab, radius)
        })
        .map_err(query_error)
    }

    fn links(&self, prefab: &str) -> PyResult<PyJson> {
        PyJson::serialize(self.0.links(prefab).map_err(query_error)?)
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<PyJson> {
        py.detach(|| PyJson::serialize(&*self.0))
    }

    fn encode<'py>(&self, py: Python<'py>, format: &str) -> PyResult<Bound<'py, PyAny>> {
        let encode: fn(&RawMapView) -> anyhow::Result<Vec<u8>> = match format {
            "cbor" => RawMapView::to_cbor,
            "json" => |map| Ok(serde_json::to_vec(map)?),
            _ => return Err(invalid("map format must be cbor or json")),
        };
        let map = self.0.clone();
        future_into_py(py, blocking(move || encode(&map)))
    }

    #[pyo3(signature = (format, *, scale=None, layers=None, exclude=None, prefabs=None, patch=None, embed_map=false))]
    #[allow(clippy::too_many_arguments)]
    fn render<'py>(
        &self,
        py: Python<'py>,
        format: &str,
        scale: Option<&Bound<'_, PyAny>>,
        layers: Option<&Bound<'_, PyAny>>,
        exclude: Option<&Bound<'_, PyAny>>,
        prefabs: Option<&Bound<'_, PyAny>>,
        patch: Option<&Bound<'_, PyAny>>,
        embed_map: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let format = format.parse().map_err(anyhow_error)?;
        let scale = scale
            .map(|s| bounded_int(s, 1, u32::MAX.into(), "scale must be a positive integer"))
            .transpose()?;
        let layers = layers.map(deserialize_py).transpose()?;
        let exclude = exclude.map(deserialize_py).transpose()?.unwrap_or_default();
        let prefabs = prefabs.map(deserialize_py).transpose()?.unwrap_or_default();
        // A preview may include every cell and a complete u16 palette.
        let patch = patch
            .map(|value| {
                let limit = self.0.tiles.len() + usize::from(u16::MAX) + 32;
                crate::read_json_fields(value, 0, &mut 0, limit, crate::JsonInput::IntegerKeys)
            })
            .transpose()?;
        let map = self.0.clone();
        future_into_py(
            py,
            blocking(move || {
                let options = RenderOptions {
                    scale,
                    layers,
                    exclude,
                    prefabs,
                    patch: patch.map(serde_json::from_value).transpose()?,
                    embed_map,
                };
                RawMapView::render(&map, format, &options)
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
        blocking_json(py, move || RawMapView::compare(&left, &right, &fields))
    }

    fn compare_terrain_region<'py>(
        &self,
        py: Python<'py>,
        other: &Self,
        region: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let region = deserialize_py(region)?;
        let (left, right) = (self.0.clone(), other.0.clone());
        blocking_json(py, move || {
            RawMapView::compare_terrain_region(&left, &right, &region)
        })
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
        MapInput::Path(path) => Ok(maps::read_image_origin(&path)?),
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
        Ok(maps::compare_generated(
            &left.world_bytes()?,
            &right.world_bytes()?,
        )?)
    })
}

#[pyfunction]
#[pyo3(signature = (source, *, shard=None, snapshot=None, fields=None))]
pub(super) fn read_map<'py>(
    py: Python<'py>,
    source: &Bound<'_, PyAny>,
    shard: Option<String>,
    snapshot: Option<&Bound<'_, PyAny>>,
    fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let snapshot = self::snapshot(snapshot)?;
    let fields = options(fields)?;
    let source = MapInput::from_python(source)?;
    future_into_py(py, async move {
        let map = match source {
            MapInput::Path(path) => maps::read_path(path, shard, snapshot, fields)
                .await
                .map_err(anyhow_error)?,
            MapInput::Imported(archive) => {
                let shard =
                    shard.ok_or_else(|| invalid("reading a cluster archive requires a shard"))?;
                blocking(move || maps::read_imported(&archive, &shard, snapshot, &fields)).await?
            }
            MapInput::World(bytes) => {
                if shard.is_some() || snapshot.is_some() {
                    return Err(invalid(
                        "a standalone world file does not select a shard or snapshot",
                    ));
                }
                blocking(move || maps::decode_raw(&bytes, &fields)).await?
            }
        };
        Ok(MapView::from(map))
    })
}

#[pyfunction]
#[pyo3(signature = (room, *, fields=None, timeout=None, snapshots=None))]
pub(super) fn refresh_maps<'py>(
    py: Python<'py>,
    room: PathBuf,
    fields: Option<&Bound<'_, PyAny>>,
    timeout: Option<&Bound<'_, PyAny>>,
    snapshots: Option<PathBuf>,
) -> PyResult<Bound<'py, PyAny>> {
    let fields = options(fields)?;
    let timeout = positive_duration(timeout, "timeout")?
        .unwrap_or_else(|| Duration::from_secs_f64(dst_server::runtime::model::COMMAND_TIMEOUT));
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

#[pyfunction]
pub(super) fn start_export(
    save: PyRef<'_, Save>,
    selected: &Bound<'_, PyAny>,
    destination: PathBuf,
) -> PyResult<GenerationBatch> {
    let selected: Vec<SnapshotRef> = deserialize_py(selected)?;
    let save = save.inner.clone();
    let job = worldgen_batch::GenerationBatch::single(move |cancel| {
        Ok(save.export_snapshots_with(&selected, &destination, &cancel)?)
    });
    Ok(GenerationBatch::new(job, |py, ()| Ok(py.None())))
}

#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct GameEngine(maps::GameEngine);

#[pymethods]
impl GameEngine {
    #[new]
    #[pyo3(signature = (install, *, stage=None, timeout=None))]
    fn new(
        install: PathBuf,
        stage: Option<&str>,
        timeout: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut game = maps::GameEngine::new(install);
        if let Some(stage) = stage {
            game.stage = parse(stage)?;
        }
        if let Some(duration) = positive_duration(timeout, "timeout")? {
            game.timeout = duration;
        }
        Ok(Self(game))
    }

    #[getter]
    fn install(&self) -> &std::path::Path {
        &self.0.install
    }

    #[getter]
    fn stage(&self) -> PyResult<PyJson> {
        PyJson::serialize(self.0.stage)
    }

    #[getter]
    fn timeout(&self) -> f64 {
        self.0.timeout.as_secs_f64()
    }
}

fn generate_source(source: &Bound<'_, PyAny>) -> PyResult<Option<maps::GenerateSource>> {
    if source.is_none() {
        return Ok(None);
    }
    let native = source.getattr_opt("_native")?;
    let source = native.as_ref().unwrap_or(source);
    Ok(Some(
        if let Ok(config) = source.extract::<PyRef<'_, Configuration>>() {
            config.cluster()?.into()
        } else if let Ok(save) = source.extract::<PyRef<'_, Save>>() {
            save.inner.clone().into()
        } else {
            source.extract::<PathBuf>()?.into()
        },
    ))
}

fn generate_options(item: &Bound<'_, PyAny>) -> PyResult<GenerateOptions> {
    let engine = item.getattr("engine")?;
    let engine = if engine.is_none() {
        None
    } else if let Ok(game) = engine.extract::<PyRef<'_, GameEngine>>() {
        Some(Engine::Game(game.0.clone()))
    } else if engine.extract::<&str>()? == "rust" {
        Some(Engine::Rust)
    } else {
        return Err(invalid("engine must be 'rust' or a GameEngine"));
    };
    let seed = item.getattr("seed")?;
    let seeds = item.getattr("seeds")?;
    Ok(GenerateOptions {
        source: generate_source(&item.getattr("source")?)?,
        engine,
        location: deserialize_py(&item.getattr("location")?)?,
        seed: (!seed.is_none()).then(|| extract_seed(&seed)).transpose()?,
        seeds: (!seeds.is_none())
            .then(|| shard_seeds(&seeds))
            .transpose()?,
        fields: deserialize_py(&item.getattr("fields")?)?,
        session: item.getattr("session")?.extract()?,
        snapshots: item.getattr("snapshots")?.extract()?,
        playable: item.getattr("playable")?.extract()?,
        maps: item.getattr("maps")?.extract()?,
    })
}

#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct Generator(maps::Generator);

#[pymethods]
impl Generator {
    #[new]
    fn new(defaults: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self(maps::Generator::new(generate_options(defaults)?)))
    }

    #[pyo3(signature = (source, *, concurrency=None))]
    fn generate_many(
        &self,
        source: &Bound<'_, PyAny>,
        concurrency: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<GenerationBatch> {
        let (state, jobs, items) = inputs(source, concurrency, generate_options)?;
        let generator = self.0.clone();
        let items = items.map(move |item| Ok(generator.options(item?)));
        let batch = worldgen_batch::try_generate_worlds(
            jobs.unwrap_or(maps::DEFAULT_GENERATION_CONCURRENCY),
            items,
        );
        Ok(GenerationBatch::new(batch, generation).with_source(state))
    }
}

fn generation(py: Python<'_>, value: maps::Generation) -> PyResult<Py<PyAny>> {
    let shards = PyDict::new(py);
    for (name, shard) in value.shards {
        shards.set_item(name, generated_shard(py, shard)?)?;
    }
    Ok(shards.into_any().unbind())
}

fn generated_shard(py: Python<'_>, shard: maps::GeneratedShard) -> PyResult<Py<PyAny>> {
    let data = PyDict::new(py);
    data.set_item("map", MapView::from(shard.map))?;
    data.set_item("requested_seed", shard.requested_seed)?;
    data.set_item("attempts", PyJson::serialize(shard.attempts)?)?;
    data.set_item(
        "playable_snapshot",
        PyJson::serialize(shard.playable_snapshot)?,
    )?;
    data.set_item(
        "placements",
        py.detach(|| PyJson::serialize(shard.placements))?,
    )?;
    data.set_item("swaps", PyJson::serialize(shard.swaps)?)?;
    Ok(data.into_any().unbind())
}

fn json_item<T: Serialize>(py: Python<'_>, value: T) -> PyResult<Py<PyAny>> {
    Ok(PyJson::serialize(value)?.into_pyobject(py)?.unbind())
}

fn map_item(py: Python<'_>, map: RawMapView) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, MapView::from(map))?.into_any())
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type BatchNext = PyResult<Option<(usize, Py<PyAny>)>>;

trait BatchInner: Send {
    fn admit(&mut self);
    fn next(&mut self) -> BoxFuture<'_, BatchNext>;
    fn acknowledge(&mut self);
    fn close(&mut self) -> BoxFuture<'_, dst_server::runtime::model::Result<()>>;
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
            let Some(mut item) = self.batch.next_admitted().await else {
                return Ok(None);
            };
            Python::attach(|py| {
                loop {
                    let (index, result) = item;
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
                    // A search miss can share this event-loop trip with the next ready result.
                    if value.is_none(py)
                        && let Some(next) = self.batch.ready_unacked()
                    {
                        item = next;
                        continue;
                    }
                    return Ok(Some((index, value)));
                }
            })
        })
    }

    fn acknowledge(&mut self) {
        self.batch.acknowledge();
    }

    fn close(&mut self) -> BoxFuture<'_, dst_server::runtime::model::Result<()>> {
        Box::pin(self.batch.close())
    }
}

#[pyclass(module = "dst_server._native", frozen, generic)]
pub(super) struct GenerationBatch {
    stream: Arc<Mutex<dyn BatchInner>>,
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
            stream: Arc::new(Mutex::new(TypedBatch { batch, encode })),
            source: None,
            cancellation,
        }
    }

    fn with_source(mut self, source: Source) -> Self {
        self.source = Some(source);
        self
    }

    fn try_stream(&self) -> PyResult<OwnedMutexGuard<dyn BatchInner>> {
        self.stream
            .clone()
            .try_lock_owned()
            .map_err(|_| PyRuntimeError::new_err("generation batch already in use"))
    }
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
    concurrency: Option<&Bound<'_, PyAny>>,
    extract: fn(&Bound<'_, PyAny>) -> PyResult<T>,
) -> PyResult<(
    Source,
    Option<NonZeroUsize>,
    impl Iterator<Item = anyhow::Result<T>> + Send + 'static + use<T>,
)> {
    let jobs = concurrency
        .map(|value| {
            bounded_int(
                value,
                1,
                usize::MAX as u64,
                "concurrency must be a positive integer",
            )
        })
        .transpose()?
        .and_then(NonZeroUsize::new);
    let iter = source.try_iter()?;
    let state = Arc::new(StdMutex::new(Input {
        iter: Some(iter.unbind()),
        ..Input::default()
    }));
    let next = state.clone();
    let items = std::iter::from_fn(move || {
        Python::attach(|py| {
            // Release the lock before invoking user code or running a generator finalizer.
            let mut iter = next.lock().unwrap().iter.take()?.into_bound(py);
            let item = iter.next()?;
            let more = item.is_ok();
            let result = item.and_then(|item| extract(&item));
            let mut state = next.lock().unwrap();
            if more {
                state.iter = Some(iter.unbind());
            }
            match result {
                Err(error) if !error.is_instance_of::<PyException>(py) => {
                    state.interrupt = Some(error);
                    None
                }
                result => Some(result.map_err(Into::into)),
            }
        })
    });
    Ok((state, jobs, items))
}

fn in_context(
    callback: Bound<'_, PyAny>,
) -> PyResult<impl Fn(Python<'_>, Py<PyAny>) -> PyResult<Py<PyAny>> + use<>> {
    let context = callback
        .py()
        .import("contextvars")?
        .call_method0("copy_context")?
        .unbind();
    let callback = callback.unbind();
    Ok(move |py: Python<'_>, value: Py<PyAny>| {
        // A Context cannot be entered concurrently. Isolate each callback's writes.
        let local = context.bind(py).call_method0("copy")?;
        Ok(local
            .call_method1("run", (callback.bind(py), value))?
            .unbind())
    })
}

fn seed_filter(item: &Bound<'_, PyAny>) -> PyResult<maps::SeedFilter> {
    let mut filter = maps::SeedFilter {
        tasks: item.getattr("tasks")?.extract()?,
        assigned_layouts: item.getattr("assigned_layouts")?.extract()?,
        grass: item.getattr("grass")?.extract()?,
        twigs: item.getattr("twigs")?.extract()?,
        berries: item.getattr("berries")?.extract()?,
        ..Default::default()
    };
    filter.validate().map_err(py_error)?;
    if !item.getattr("accept")?.is_none() {
        let accept = in_context(item.getattr("_accept")?)?;
        filter.predicate = Some(Arc::new(move |level| {
            let level = PyJson::serialize(level)?;
            Python::attach(|py| {
                let value = accept(py, level.into_pyobject(py)?.unbind())?;
                Ok(value.bind(py).extract()?)
            })
        }));
    }
    Ok(filter)
}

#[pyfunction]
#[pyo3(signature = (seeds, filter, *, task_set=None, starting_variety=None, concurrency=None))]
pub(super) fn search_batch(
    seeds: &Bound<'_, PyAny>,
    filter: &Bound<'_, PyAny>,
    task_set: Option<&str>,
    starting_variety: Option<&str>,
    concurrency: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let (state, concurrency, seeds) = inputs(seeds, concurrency, extract_seed)?;
    let options = maps::seeds::SearchOptions {
        task_set: task_set.map(parse).transpose()?.unwrap_or_default(),
        starting_variety: starting_variety.map(parse).transpose()?.unwrap_or_default(),
        seed_filter: seed_filter(filter)?,
        concurrency: concurrency.unwrap_or_else(maps::default_search_concurrency),
    };
    let batch = worldgen_batch::try_search_seeds(seeds, options);
    Ok(
        GenerationBatch::new(batch, |py, seed| Ok(seed.into_pyobject(py)?.unbind()))
            .with_source(state),
    )
}

#[pyfunction]
#[pyo3(signature = (seeds, filter, placed_layouts, select, *, source, location, fields=None, concurrency=None))]
#[allow(clippy::too_many_arguments)]
pub(super) fn map_search_batch(
    seeds: &Bound<'_, PyAny>,
    filter: &Bound<'_, PyAny>,
    placed_layouts: Vec<String>,
    select: &Bound<'_, PyAny>,
    source: &Bound<'_, PyAny>,
    location: &str,
    fields: Option<&Bound<'_, PyAny>>,
    concurrency: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let (state, concurrency, seeds) = inputs(seeds, concurrency, extract_seed)?;
    let options = maps::SearchOptions {
        source: generate_source(source)?,
        location: parse(location)?,
        fields: options(fields)?,
        seed_filter: seed_filter(filter)?,
        placed_layouts,
        concurrency: concurrency.unwrap_or_else(maps::default_search_concurrency),
    };
    let select = in_context(select.clone())?;
    let batch = worldgen_batch::try_select_maps(seeds, options, move |shard| {
        Python::attach(|py| {
            let value = select(py, generated_shard(py, shard)?)?;
            Ok((!value.bind(py).is_none()).then_some(value))
        })
    });
    Ok(
        GenerationBatch::new(batch, |py, found| Ok(found.unwrap_or_else(|| py.None())))
            .with_source(state),
    )
}

#[pyfunction]
#[pyo3(signature = (seeds, *, concurrency=None))]
pub(super) fn story_batch(
    seeds: &Bound<'_, PyAny>,
    concurrency: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let (state, jobs, seeds) = inputs(seeds, concurrency, extract_seed)?;
    let batch = worldgen_batch::try_surface_stories(
        jobs.unwrap_or(maps::DEFAULT_GENERATION_CONCURRENCY),
        seeds,
    );
    Ok(GenerationBatch::new(batch, json_item).with_source(state))
}

#[pyfunction]
#[pyo3(signature = (seeds, *, location, stage=None, fields=None, concurrency=None))]
pub(super) fn preview_batch(
    seeds: &Bound<'_, PyAny>,
    location: &str,
    stage: Option<&str>,
    fields: Option<&Bound<'_, PyAny>>,
    concurrency: Option<&Bound<'_, PyAny>>,
) -> PyResult<GenerationBatch> {
    let (state, jobs, seeds) = inputs(seeds, concurrency, extract_seed)?;
    let options = maps::seeds::PreviewOptions {
        location: parse(location)?,
        stage: stage.map(parse).transpose()?.unwrap_or_default(),
        fields: options(fields)?,
    };
    let batch = worldgen_batch::try_preview_maps(
        jobs.unwrap_or(maps::DEFAULT_GENERATION_CONCURRENCY),
        seeds,
        options,
    );
    Ok(GenerationBatch::new(batch, map_item).with_source(state))
}

#[pymethods]
impl GenerationBatch {
    /// Check on first read. A suspended generator must finish in the caller's context.
    fn claim_input(&self, py: Python<'_>) -> PyResult<bool> {
        let Some(source) = &self.source else {
            return Ok(false);
        };
        let generator = py.import("types")?.getattr("GeneratorType")?;
        let mut input = source.lock().unwrap();
        if let Some(iter) = &input.iter
            && iter.bind(py).is_exact_instance(&generator)
        {
            if iter.bind(py).getattr("gi_suspended")?.is_truthy()? {
                return Ok(false);
            }
            input.close_generator = true;
        }
        Ok(true)
    }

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
        // Ready items need only an asyncio yield for fairness and cancellation.
        let mut read = Box::pin(async move { stream.next().await });
        match read.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => py.import("asyncio")?.call_method1("sleep", (0, result?)),
            Poll::Pending => future_into_py(py, read),
        }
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
    task_set: Option<&str>,
    starting_variety: Option<&str>,
    choose: fn(u32, maps::seeds::SelectionOptions) -> dst_server::Result<T>,
) -> PyResult<PyJson> {
    let options = maps::seeds::SelectionOptions {
        task_set: task_set.map(parse).transpose()?.unwrap_or_default(),
        starting_variety: starting_variety.map(parse).transpose()?.unwrap_or_default(),
    };
    PyJson::serialize(choose(seed, options).map_err(py_error)?)
}

#[pyfunction]
#[pyo3(signature = (seed, *, task_set=None, starting_variety=None))]
pub(super) fn choose_tasks(
    #[pyo3(from_py_with = extract_seed)] seed: u32,
    task_set: Option<&str>,
    starting_variety: Option<&str>,
) -> PyResult<PyJson> {
    choose_vanilla(
        seed,
        task_set,
        starting_variety,
        maps::seeds::choose_tasks_with,
    )
}

#[pyfunction]
#[pyo3(signature = (seed, *, task_set=None, starting_variety=None))]
pub(super) fn choose_layouts(
    #[pyo3(from_py_with = extract_seed)] seed: u32,
    task_set: Option<&str>,
    starting_variety: Option<&str>,
) -> PyResult<PyJson> {
    choose_vanilla(
        seed,
        task_set,
        starting_variety,
        maps::seeds::choose_layouts_with,
    )
}

/// Generate mainland and lunar region story graphs for the first surface attempt.
#[pyfunction]
pub(super) fn surface_story<'py>(
    py: Python<'py>,
    #[pyo3(from_py_with = extract_seed)] seed: u32,
) -> PyResult<Bound<'py, PyAny>> {
    blocking_json(py, move || worldgen::vanilla::story::surface_story(seed))
}

/// Generate the first room graph of a vanilla cave.
#[pyfunction]
pub(super) fn cave_story<'py>(
    py: Python<'py>,
    #[pyo3(from_py_with = extract_seed)] seed: u32,
) -> PyResult<Bound<'py, PyAny>> {
    blocking_json(py, move || worldgen::vanilla::story::cave_story(seed))
}

/// Return the surface's first road network in tile coordinates.
#[pyfunction]
pub(super) fn surface_roads(#[pyo3(from_py_with = extract_seed)] seed: u32) -> GenerationBatch {
    let batch = worldgen_batch::GenerationBatch::preview(move |check| {
        worldgen::vanilla::surface_roads_checked(seed, check)
    });
    GenerationBatch::new(batch, json_item)
}

/// Compute both lunar bridges and the final site positions on the first surface attempt.
#[pyfunction]
pub(super) fn surface_sites(#[pyo3(from_py_with = extract_seed)] seed: u32) -> GenerationBatch {
    let batch =
        worldgen_batch::GenerationBatch::preview(move |check| worldgen::surface_sites(seed, check));
    GenerationBatch::new(batch, json_item)
}

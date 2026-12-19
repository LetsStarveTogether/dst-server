# ruff: file-ignore[private-member-access]
"""Read, render and generate Don't Starve Together worlds on the host."""

from dataclasses import dataclass
from typing import Any, Literal, Self, SupportsIndex, TypedDict, Unpack
lazy from asyncio import Future, Lock, ensure_future, shield
lazy from collections.abc import Awaitable, Callable, Iterable, Mapping, Sequence
lazy from contextvars import Context, copy_context
lazy from os import PathLike

from dst_server._records import Record, error
lazy from dst_server import _native, saves
lazy from dst_server._cleanup import finish
lazy from dst_server._native import GameEngine, Region, distance
lazy from dst_server._native import MapView as _NativeMapView
lazy from dst_server.archive import ImportedCluster
lazy from dst_server.config import ClusterConfig

type Grass = Literal["regular grass", "grass gekko"]
type Twigs = Literal["regular twigs", "twiggy trees"]
type Berries = Literal["regular berries", "juicy berries"]
type Point = tuple[float, float]
type Tile = tuple[int, int]
type Link = tuple[Point, Point]
type TerrainStage = Literal[
    "converted", "separated", "connected", "ground", "populated", "ocean"
]
type MapStage = Literal[
    "saved",
    "after_tile_conversion",
    "after_island_separation",
    "after_connectivity",
    "after_ground_layouts",
    "after_room_population",
    "after_ocean_population",
    "at_generation",
    "after_startup",
]
type GridLayer = Literal["tiledata", "nav", "nodeidtilemap"]
type MapLayer = Literal[
    "default",
    "navigation",
    "ocean",
    "terrain",
    "roads",
    "connections",
    "portals",
    "wormholes",
    "resurrection",
    "landmarks",
    "bosses",
    "structures",
    "resources",
    "creatures",
    "items",
    "raw",
]
type Path = str | PathLike[str]
type Source = Path | ClusterConfig | saves.Save
type Location = Literal["surface", "cave"]
type Engine = Literal["rust"] | GameEngine


class MapFields(TypedDict, total=False, closed=True):
    layers: list[MapLayer] | tuple[MapLayer, ...]
    roads: bool
    grids: list[GridLayer] | tuple[GridLayer, ...]
    topology: bool
    adjacency: bool
    prefabs: list[str] | tuple[str, ...]


class IndexedTiles(TypedDict, closed=True):
    palette: Mapping[int, str] | Mapping[str, str] | Mapping[int | str, str]
    indices: list[int] | tuple[int, ...]


class TilePatch(TypedDict, closed=True):
    x: int
    y: int
    width: int
    height: int
    tiles: list[str] | tuple[str, ...] | IndexedTiles


class TerrainRegion(TypedDict, closed=True):
    left: Sequence[int]
    right: Sequence[int]
    size: Sequence[int]


@dataclass(frozen=True, slots=True)
class MapOrigin(Record):
    stage: MapStage
    build_version: str | None = None
    seed: int | float | str | None = None
    shard: str | None = None
    session: str | None = None
    snapshot_id: int | None = None


@dataclass(frozen=True, slots=True)
class ImageOrigin(MapOrigin):
    game: Literal["Don't Starve Together"] = "Don't Starve Together"
    preview_patch: bool = False


@dataclass(frozen=True, slots=True)
class MapEntity(Record):
    x: float
    z: float
    id: int | None
    target: int | None

    @property
    def position(self) -> Point:
        return self.x, self.z

    def distance_to(self, other: MapEntity) -> float:
        """Straight-line world distance. Four world units span one tile."""
        return distance(self.position, other.position)


@dataclass(frozen=True, slots=True)
class Room(Record):
    id: int
    name: str
    task: str
    tags: list[str] | None


@dataclass(frozen=True, slots=True)
class MapRoad(Record):
    weight: float
    points: list[list[float]]


@dataclass(frozen=True, slots=True)
class CellDifference(Record):
    changed: int
    unknown: int
    bounds: list[int] | None


@dataclass(frozen=True, slots=True)
class FieldDifference(Record):
    status: Literal[
        "equal", "different", "cells", "entities", "unavailable", "incomparable"
    ]
    changed: int | None = None
    unknown: int | None = None
    bounds: list[int] | None = None
    added: int | None = None
    removed: int | None = None
    left: str | None = None
    right: str | None = None
    reason: str | None = None


@dataclass(frozen=True, slots=True)
class MapDifference(Record):
    left_size: list[int]
    right_size: list[int]
    terrain: CellDifference | None
    fields: dict[str, FieldDifference]


@dataclass(frozen=True, slots=True)
class GenerationDifference(Record):
    sections: list[str]
    prefabs: list[str]


async def _difference[T: Record](
    model: type[T], pending: Awaitable[dict[str, Any]]
) -> T:
    return model.from_dict(await pending)


class MapView:  # ruff: ignore[too-many-public-methods]
    """An in-memory projection that remains valid after the source is closed."""

    __slots__ = ("_native",)

    def __init__(self, view: _NativeMapView) -> None:
        self._native = view

    @property
    def width(self) -> int:
        return self._native.width

    @property
    def height(self) -> int:
        return self._native.height

    @property
    def origin(self) -> MapOrigin:
        return MapOrigin.from_dict(self._native.origin)

    @property
    def tile_names(self) -> dict[int, str]:
        return self._native.tile_names

    @property
    def tiles(self) -> bytes:
        """Row-major terrain IDs as little-endian unsigned 16-bit values."""
        return self._native.tiles

    @property
    def roads(self) -> dict[int, MapRoad] | None:
        roads = self._native.roads
        if roads is None:
            return None
        return {key: MapRoad(**road) for key, road in roads.items()}

    @property
    def topology(self) -> Any:
        return self._native.topology

    @property
    def adjacency(self) -> Any:
        return self._native.adjacency

    def grid(self, name: GridLayer) -> bytes | None:
        """Read a selected auxiliary grid in the same format as tiles."""
        return self._native.grid(name)

    def world_to_tile(self, point: Point) -> Tile:
        return self._native.world_to_tile(point)

    def tile_to_world(self, tile: Tile) -> Point:
        """Return the world coordinates of the tile center."""
        return self._native.tile_to_world(tile)

    def tile_at(self, point: Point) -> int:
        return self._native.tile_at(point)

    def land(self) -> Region:
        return self._native.land()

    def ocean(self) -> Region:
        return self._native.ocean()

    def terrain(self, names: Sequence[str]) -> Region:
        """Select terrain by names in this map's tile dictionary."""
        return self._native.terrain(names)

    def points(self, points: Sequence[Point] | str) -> Region:
        """Select the tiles under explicit positions or a named group of sites."""
        return self._native.points(points)

    def road_region(self) -> Region:
        """Select the tiles along road centerlines."""
        return self._native.road_region()

    def rooms(self) -> list[Room]:
        return [Room(**item) for item in self._native.rooms()]

    def room_at(self, point: Point) -> Room | None:
        room = self._native.room_at(point)
        return None if room is None else Room(**room)

    def room_region(self, ids: Sequence[int]) -> Region:
        return self._native.room_region(ids)

    def sites(self, name: str) -> list[Point]:
        """Collapse landmark states at the same position."""
        return self._native.sites(name)

    def passages(self, name: str) -> list[Link]:
        """Return each reciprocal passage once, across landmark states."""
        return self._native.passages(name)

    def nearest(self, a: str, b: str) -> tuple[MapEntity, MapEntity] | None:
        """Closest distinct instances of two exact prefabs."""
        pair = self._native.nearest(a, b)
        return None if pair is None else (MapEntity(**pair[0]), MapEntity(**pair[1]))

    def entities(self, prefab: str) -> list[MapEntity]:
        """Return all instances, raising DstError if the group is unavailable."""
        return [MapEntity(**item) for item in self._native.entities(prefab)]

    def count(self, prefab: str, *, within: Region | None = None) -> int:
        """Count each instance, even when several occupy one tile."""
        return self._native.count(prefab, within=within)

    def near(self, a: str, b: str, radius: float) -> bool:
        """Whether two distinct entities are at most radius world units apart."""
        return self._native.near(a, b, radius)

    def count_within(
        self, center: Point | MapEntity, prefab: str, radius: float
    ) -> int:
        """Include the center if it belongs to the group."""
        point = center.position if isinstance(center, MapEntity) else center
        return self._native.count_within(point, prefab, radius)

    def links(self, prefab: str) -> list[tuple[MapEntity, MapEntity]]:
        """Return both directions of each reciprocal pair in this group."""
        return [(MapEntity(**a), MapEntity(**b)) for a, b in self._native.links(prefab)]

    def to_dict(self) -> dict[str, Any]:
        return self._native.to_dict()

    def encode(self, format: Literal["cbor", "json"] = "cbor") -> Awaitable[bytes]:
        """Encode this view as portable CBOR or as JSON for inspection."""
        return self._native.encode(format)

    def render(
        self,
        format: Literal["png", "webp", "svg"] = "png",
        *,
        scale: int | None = None,
        layers: list[MapLayer] | tuple[MapLayer, ...] | None = None,
        exclude: list[MapLayer] | tuple[MapLayer, ...] | None = None,
        prefabs: list[str] | tuple[str, ...] | None = None,
        patch: TilePatch | None = None,
        embed_map: bool = False,
    ) -> Awaitable[bytes]:
        """Render PNG, WebP or SVG with +z up. Use layers=[] for terrain alone."""
        return self._native.render(
            format,
            scale=scale,
            layers=layers,
            exclude=exclude,
            prefabs=prefabs,
            patch=patch,
            embed_map=embed_map,
        )

    def compare(
        self, other: MapView, *, fields: MapFields | None = None
    ) -> Awaitable[MapDifference]:
        return _difference(
            MapDifference, self._native.compare(other._native, fields=fields)
        )

    def compare_terrain_region(
        self, other: MapView, region: TerrainRegion
    ) -> Awaitable[CellDifference]:
        bounds = {key: tuple(pair) for key, pair in region.items()}
        return _difference(
            CellDifference, self._native.compare_terrain_region(other._native, bounds)
        )


async def read(
    source: Path | ImportedCluster | saves.Save,
    *,
    shard: str | None = None,
    snapshot: int | None = None,
    fields: MapFields | None = None,
) -> MapView:
    """Read one saved world or an encoded map, optionally selecting a shard."""
    if isinstance(source, saves.Save):
        if shard is None:
            failure = error("invalid", "reading a save requires a shard")
            raise failure
        return await source.read_map(shard, snapshot=snapshot, fields=fields)
    value = source._native if isinstance(source, ImportedCluster) else source
    return MapView(
        await _native.read_map(value, shard=shard, snapshot=snapshot, fields=fields)
    )


async def decode(data: bytes, *, fields: MapFields | None = None) -> MapView:
    """Decode a native world, portable CBOR or an embedded SVG."""
    if not isinstance(data, bytes):
        message = "decode expects bytes. Use read() for paths."
        raise TypeError(message)
    return MapView(await _native.read_map(data, fields=fields))


async def refresh(
    source: Path,
    *,
    fields: MapFields | None = None,
    timeout: float | None = None,  # ruff: ignore[async-function-with-timeout]
    snapshots: Path | None = None,
) -> dict[str, MapView]:
    """Request one coordinated save and read the returned snapshot for each shard."""
    views = await _native.refresh_maps(
        source, fields=fields, timeout=timeout, snapshots=snapshots
    )
    return {name: MapView(view) for name, view in views.items()}


async def read_image_origin(source: Path | bytes) -> ImageOrigin:
    return ImageOrigin.from_dict(await _native.read_image_origin(source))


async def compare_generated(
    left: Path | bytes, right: Path | bytes
) -> GenerationDifference:
    return GenerationDifference(**await _native.compare_generated(left, right))


@dataclass(frozen=True, slots=True)
class GenerationAttempts(Record):
    generate_new_calls: int
    finished_attempts: int
    retries: int
    exhausted_calls: int
    outer_restarts: int


@dataclass(frozen=True, slots=True)
class PrefabSwaps(Record):
    grass: Grass
    twigs: Twigs
    berries: Berries


@dataclass(frozen=True, slots=True)
class Placement(Record):
    """A ground layout with the lower left tile of its reserved square."""

    name: str
    room: str
    tile: Tile
    position: Point


@dataclass(frozen=True, slots=True)
class GeneratedShard(Record):
    map: MapView
    requested_seed: int | None
    attempts: GenerationAttempts | None
    playable_snapshot: saves.SnapshotRef | None
    placements: list[Placement] | None
    swaps: PrefabSwaps | None


def _generated_shard(item: dict[str, Any]) -> GeneratedShard:
    item["map"] = MapView(item["map"])
    return GeneratedShard.from_dict(item)


@dataclass(frozen=True, slots=True)
class Generation(Record):
    shards: dict[str, GeneratedShard]

    @classmethod
    def _from_native(cls, values: dict[str, dict[str, Any]]) -> Self:
        return cls({name: _generated_shard(item) for name, item in values.items()})


class MapBatch[T]:
    """Iterate by completion order. Use async with to await cleanup on early exit.

    The batch has exclusive use of generators it starts and closes them in the
    same context used for iteration. Consume an already-started generator in
    the task that started it.
    """

    __slots__ = ("_batch", "_closing", "_context", "_convert", "_pending", "_reading")

    def __init__(
        self,
        batch: _native.GenerationBatch[Any],
        convert: Callable[[Any], T] | None = None,
    ) -> None:
        self._convert = convert
        self._batch = batch
        self._reading = Lock()
        self._context: Context | None = None
        self._pending: Future[tuple[int, Any] | None] | None = None
        self._closing: Future[None] | None = None

    def __aiter__(self) -> Self:
        return self

    def _call[R](self, call: Callable[[], R]) -> R:
        return call() if self._context is None else self._context.run(call)

    async def __anext__(self) -> tuple[int, T | Exception]:
        async with self._reading:
            if self._closing is not None:
                raise StopAsyncIteration
            if self._pending is None:
                if self._context is None and self._batch.claim_input():
                    self._context = copy_context()
                self._pending = ensure_future(self._call(self._batch.next))
            read = shield(self._pending)
            try:
                result = await read
            except BaseException as exc:
                # Consume a worker error, but keep a result if the reader was cancelled.
                if read.done() and not read.cancelled() and read.exception() is exc:
                    self._pending = None
                raise
            self._pending = None
            if result is None or self._closing is not None:
                raise StopAsyncIteration
            index, value = result
            if self._convert is not None and not isinstance(value, Exception):
                value = self._convert(value)
            self._batch.acknowledge()
            return index, value

    async def aclose(self) -> None:
        await finish(self._close())

    def _close(self) -> Future[None]:
        if self._closing is None:
            if self._pending is not None:
                self._pending.cancel()
                self._pending = None
            self._closing = ensure_future(self._call(self._batch.close))
            self._context = None
        return self._closing

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, exc_type: object, *_: object) -> None:
        await finish(self._close(), propagating=exc_type is not None)


async def _single[T](job: _native.GenerationBatch[T]) -> T:
    async with MapBatch[T](job) as batch:
        _, result = await anext(batch)
        if isinstance(result, Exception):
            raise result
        return result


class _Outputs(TypedDict, total=False):
    source: Source | None
    engine: Engine | None
    fields: MapFields | None
    snapshots: Path | None
    playable: Path | None
    maps: Path | None


class _World(_Outputs, total=False, closed=True):
    seeds: Mapping[str, SupportsIndex] | None


class _Single(_Outputs, total=False, closed=True):
    session: str | None


@dataclass(frozen=True, slots=True, kw_only=True)
class GenerateOptions:
    """A world request. Omitted values inherit the generator's defaults."""

    source: Source | None = None
    engine: Engine | None = None
    fields: MapFields | None = None
    seeds: Mapping[str, SupportsIndex] | None = None
    snapshots: Path | None = None
    playable: Path | None = None
    maps: Path | None = None
    location: Location | None = None
    seed: SupportsIndex | None = None
    session: str | None = None

    @classmethod
    def surface(
        cls, seed: SupportsIndex | None = None, **options: Unpack[_Single]
    ) -> Self:
        return cls(location="surface", seed=seed, **options)

    @classmethod
    def cave(
        cls, seed: SupportsIndex | None = None, **options: Unpack[_Single]
    ) -> Self:
        return cls(location="cave", seed=seed, **options)


class Generator:
    """Reuse the same Rust generation defaults without changing global state."""

    __slots__ = ("_native",)

    def __init__(self, **defaults: Unpack[_World]) -> None:
        self._native = _native.Generator(GenerateOptions(**defaults))

    async def generate(self, **options: Unpack[_World]) -> Generation:
        """Generate a survival world. Only GameEngine launches a local server."""
        return await self.generate_with(GenerateOptions(**options))

    async def generate_with(self, options: GenerateOptions) -> Generation:
        result = await _single(self._native.generate_many((options,)))
        return Generation._from_native(result)

    async def generate_surface(
        self, seed: SupportsIndex | None = None, **options: Unpack[_Single]
    ) -> GeneratedShard:
        """Generate a complete surface including retries."""
        world = await self.generate_with(GenerateOptions.surface(seed, **options))
        (shard,) = world.shards.values()
        return shard

    async def generate_cave(
        self, seed: SupportsIndex | None = None, **options: Unpack[_Single]
    ) -> GeneratedShard:
        """Generate a complete cave including retries."""
        world = await self.generate_with(GenerateOptions.cave(seed, **options))
        (shard,) = world.shards.values()
        return shard

    def generate_many(
        self, inputs: Iterable[GenerateOptions], *, concurrency: int | None = None
    ) -> MapBatch[Generation]:
        """Yield results in completion order with their original zero-based indices."""
        batch = self._native.generate_many(inputs, concurrency=concurrency)
        return MapBatch(batch, Generation._from_native)


_default = Generator()
generate = _default.generate
generate_with = _default.generate_with
generate_surface = _default.generate_surface
generate_cave = _default.generate_cave
generate_many = _default.generate_many

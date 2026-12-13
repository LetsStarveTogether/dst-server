# ruff: file-ignore[private-member-access]
"""Read, render and generate Don't Starve Together worlds on the host."""

from dataclasses import dataclass
from typing import Any, Literal, Self, SupportsIndex, TypedDict, Unpack
lazy from asyncio import CancelledError, Future, Lock, ensure_future, shield
lazy from collections.abc import Awaitable, Callable, Iterable, Mapping, Sequence
lazy from contextvars import Context, copy_context
lazy from os import PathLike

from dst_server._records import Record, error
lazy from dst_server import _native, saves
lazy from dst_server._cleanup import finish
lazy from dst_server._native import GameEngine
lazy from dst_server.archive import ImportedCluster
lazy from dst_server.config import ClusterConfig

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
type Engine = Literal["rust"] | GameEngine


class MapFields(TypedDict, total=False, closed=True):
    layers: list[MapLayer] | tuple[MapLayer, ...]
    roads: bool
    grids: list[GridLayer] | tuple[GridLayer, ...]
    topology: bool
    adjacency: bool
    prefabs: list[str] | tuple[str, ...]


class TerrainRegion(TypedDict, closed=True):
    left: Sequence[int]
    right: Sequence[int]
    size: Sequence[int]


@dataclass(frozen=True, slots=True)
class MapOrigin(Record):
    stage: MapStage
    build: str | None = None
    seed: int | float | str | None = None
    shard: str | None = None
    session: str | None = None
    snapshot_id: int | None = None

    @classmethod
    def _from_native(cls, data: dict[str, Any]) -> Self:
        return cls(build=data.pop("build_version", None), **data)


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


class MapView:
    """An in-memory projection that remains valid after the source is closed."""

    __slots__ = ("_native",)

    def __init__(self, view: _native.MapView) -> None:
        self._native = view

    @property
    def width(self) -> int:
        return self._native.width

    @property
    def height(self) -> int:
        return self._native.height

    @property
    def origin(self) -> MapOrigin:
        return MapOrigin._from_native(self._native.origin)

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

    def entities(self, prefab: str) -> list[MapEntity] | None:
        items = self._native.entities(prefab)
        return None if items is None else [MapEntity(**item) for item in items]

    def to_dict(self) -> dict[str, Any]:
        return self._native.to_dict()

    def encode(self, format: Literal["cbor", "json"] = "cbor") -> Awaitable[bytes]:
        """Encode this view as portable CBOR or as JSON for inspection."""
        return self._native.encode(format)

    def render(
        self,
        format: Literal["svg", "png", "jpeg", "jpg"],
        *,
        scale: int | None = None,
        layers: list[MapLayer] | tuple[MapLayer, ...] | None = None,
        exclude: list[MapLayer] | tuple[MapLayer, ...] | None = None,
        prefabs: list[str] | tuple[str, ...] | None = None,
        options: Mapping[str, Any] | bytes | None = None,
    ) -> Awaitable[bytes]:
        """Render with +z up and standard markers. Use layers=[] for terrain alone."""
        return self._native.render(
            format,
            scale=scale,
            layers=layers,
            exclude=exclude,
            prefabs=prefabs,
            options=options,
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
    return ImageOrigin._from_native(await _native.read_image_origin(source))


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
class GeneratedShard(Record):
    map: MapView
    requested_seed: int | None
    attempts: GenerationAttempts | None
    playable_snapshot: saves.SnapshotRef | None


@dataclass(frozen=True, slots=True)
class Generation(Record):
    shards: dict[str, GeneratedShard]

    @classmethod
    def _from_native(cls, values: dict[str, dict[str, Any]]) -> Self:
        for item in values.values():
            item["map"] = MapView(item["map"])
        return cls.from_dict({"shards": values})


class MapBatch[T]:
    """Iterate by completion order. Use async with to await cleanup on early exit.

    The batch has exclusive use of generators it starts and closes them in the
    same context used for iteration. The caller owns all other iterators.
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

    async def __anext__(self) -> tuple[int, T | Exception]:
        async with self._reading:
            if self._closing is not None:
                raise StopAsyncIteration
            if self._pending is None:
                if self._context is None:
                    self._context = copy_context()
                self._pending = ensure_future(self._context.run(self._batch.next))
            # Cancelling this read leaves the same result for the next reader.
            try:
                result = await shield(self._pending)
            except CancelledError:
                raise
            except BaseException:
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
            context, self._context = self._context, None
            cleanup = (
                self._batch.close()
                if context is None
                else context.run(self._batch.close)
            )
            self._closing = ensure_future(cleanup)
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
    location: Literal["surface", "cave"] | None = None
    seed: SupportsIndex | None = None
    session: str | None = None

    @property
    def _source(self) -> _native.Configuration | _native.Save | Path | None:
        if self.source is not None and isinstance(
            self.source, (ClusterConfig, saves.Save)
        ):
            return self.source._native
        return self.source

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

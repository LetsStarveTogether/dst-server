"""Read, render and generate Don't Starve Together worlds on the host."""

from typing import Any, Literal, NotRequired, Self, SupportsIndex, TypedDict
lazy from asyncio import CancelledError, Future, Lock, ensure_future, shield
lazy from collections.abc import Iterable, Mapping, Sequence
lazy from contextvars import Context, copy_context
lazy from os import PathLike

lazy from ._cleanup import finish
lazy from ._native import GenerationBatch as _GenerationBatch
lazy from ._native import (
    MapView,
    NativeJob,
    cave_story,
    choose_layouts,
    choose_tasks,
    compare_generated,
    read_image_origin,
    read_map,
    refresh_maps,
    surface_story,
)
lazy from ._native import native_batch as _native_batch
lazy from ._native import start_export as _start_export
lazy from ._native import start_surface as _start_surface
lazy from ._native import start_vanilla as _start_vanilla
lazy from ._native import story_batch as _story_batch
lazy from ._native import surface_roads as _surface_roads
lazy from ._native import surface_sites as _surface_sites
lazy from ._native import surface_world_batch as _surface_world_batch
lazy from ._native import terrain as _terrain
lazy from ._native import terrain_batch as _terrain_batch
lazy from ._native import vanilla_room_batch as _vanilla_room_batch

__all__ = [
    "GeneratedRoom",
    "GeneratedShard",
    "GeneratedVanillaRoom",
    "GeneratedVanillaShard",
    "GridLayer",
    "ImageOrigin",
    "MapBatch",
    "MapEntity",
    "MapFields",
    "MapOrigin",
    "MapRoad",
    "MapView",
    "NativeAttempts",
    "NativeJob",
    "TerrainStage",
    "cave_story",
    "cave_terrain",
    "choose_layouts",
    "choose_tasks",
    "compare_generated",
    "export_map_snapshots",
    "generate_many",
    "generate_native",
    "generate_surface",
    "generate_vanilla",
    "read_image_origin",
    "read_map",
    "refresh_maps",
    "surface_roads",
    "surface_sites",
    "surface_stories",
    "surface_story",
    "surface_terrain",
    "surface_terrains",
    "surface_worlds",
    "vanilla_rooms",
]

type TerrainStage = Literal[
    "converted", "separated", "connected", "ground", "populated", "ocean"
]
type GridLayer = Literal["tiledata", "nav", "nodeidtilemap"]


class MapOrigin(TypedDict):
    stage: str
    build_version: NotRequired[str]
    seed: NotRequired[int | float | str]
    shard: NotRequired[str]
    session: NotRequired[str]
    snapshot_id: NotRequired[int]


class ImageOrigin(MapOrigin):
    game: Literal["Don't Starve Together"]
    preview_patch: NotRequired[Literal[True]]


class MapEntity(TypedDict):
    x: float
    z: float
    id: int | None
    target: int | None


class MapRoad(TypedDict):
    weight: float
    points: list[list[float]]


class MapFields(TypedDict, total=False):
    roads: bool
    grids: Sequence[GridLayer]
    topology: bool
    adjacency: bool
    prefabs: Sequence[str]


class NativeAttempts(TypedDict):
    generate_new_calls: int
    finished_attempts: int
    retries: int
    exhausted_calls: int
    outer_restarts: int


class GeneratedShard(TypedDict):
    map: MapView
    attempts: NativeAttempts | None
    playable_snapshot: dict[str, Any] | None


class GeneratedVanillaShard(TypedDict):
    attempt: int
    map: MapView


class GeneratedVanillaRoom(TypedDict):
    shards: dict[str, GeneratedVanillaShard]


class GeneratedRoom(TypedDict):
    shards: dict[str, GeneratedShard]


class MapBatch[T]:
    """Iterate by completion order. Use async with to await cleanup on early exit.

    The batch has exclusive use of generators it starts and closes them in the
    same context used for iteration. The caller owns all other iterators.
    """

    __slots__ = ("_batch", "_closing", "_context", "_pending", "_reading")

    def __init__(self, batch: _GenerationBatch[T]) -> None:
        self._batch = batch
        self._reading = Lock()
        self._context: Context | None = None
        self._pending: Future[tuple[int, T | Exception] | None] | None = None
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
            self._batch.acknowledge()
            return result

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


def generate_many(
    inputs: Iterable[NativeJob],
    *,
    jobs: int = 1,
    fields: MapFields | None = None,
) -> MapBatch[GeneratedRoom]:
    """Run up to jobs rooms at once. Each result includes its original input index."""
    return MapBatch(_native_batch(inputs, jobs=jobs, fields=fields))


async def generate_native(
    job: NativeJob, *, fields: MapFields | None = None
) -> GeneratedRoom:
    """Generate one room and reap its dedicated servers if the caller cancels."""
    return await _single(_native_batch((job,), jobs=1, fields=fields))


async def _single[T](job: _GenerationBatch[T]) -> T:
    async with MapBatch(job) as batch:
        _, result = await anext(batch)
        if isinstance(result, Exception):
            raise result
        return result


async def export_map_snapshots(
    room: PathLike[str] | str,
    selected: Sequence[Mapping[str, Any]],
    destination: PathLike[str] | str,
) -> None:
    """Export exact snapshot files and wait for staging cleanup on cancellation."""
    await _single(_start_export(room, selected, destination))


async def generate_surface(
    seed: SupportsIndex,
    *,
    source: PathLike[str] | str | None = None,
    session: str | None = None,
    snapshots: PathLike[str] | str | None = None,
    playable: PathLike[str] | str | None = None,
    fields: MapFields | None = None,
) -> GeneratedVanillaShard:
    """Generate a complete vanilla surface and optionally publish its initial save."""
    batch = _start_surface(
        seed,
        source=source,
        session=session,
        snapshots=snapshots,
        playable=playable,
        fields=fields,
    )
    return await _single(batch)


async def generate_vanilla(
    source: PathLike[str] | str,
    *,
    seeds: Mapping[str, SupportsIndex] | None = None,
    snapshots: PathLike[str] | str | None = None,
    playable: PathLike[str] | str | None = None,
    fields: MapFields | None = None,
) -> GeneratedVanillaRoom:
    """Generate each configured vanilla shard and optionally publish the room."""
    batch = _start_vanilla(
        source,
        seeds=seeds,
        snapshots=snapshots,
        playable=playable,
        fields=fields,
    )
    return await _single(batch)


async def surface_roads(seed: SupportsIndex) -> dict[str, Any]:
    """Return the first road network in tile coordinates."""
    return await _single(_surface_roads(seed))


async def surface_sites(seed: SupportsIndex) -> dict[str, Any]:
    """Return both lunar bridges and the final site positions."""
    return await _single(_surface_sites(seed))


async def surface_terrain(
    seed: SupportsIndex,
    *,
    stage: TerrainStage = "connected",
    fields: MapFields | None = None,
) -> MapView:
    """Project the first attempt of a small vanilla surface without roads."""
    return await _single(_terrain(seed, cave=False, stage=stage, fields=fields))


async def cave_terrain(
    seed: SupportsIndex,
    *,
    stage: Literal[
        "converted", "separated", "connected", "ground", "populated"
    ] = "connected",
    fields: MapFields | None = None,
) -> MapView:
    """Project the first attempt of a small vanilla cave."""
    return await _single(_terrain(seed, cave=True, stage=stage, fields=fields))


def surface_stories(
    seeds: Iterable[SupportsIndex], *, jobs: int = 1
) -> MapBatch[dict[str, Any]]:
    """Build standard small, roadless surface story graphs on up to jobs CPU threads."""
    return MapBatch(_story_batch(seeds, jobs=jobs))


def surface_terrains(
    seeds: Iterable[SupportsIndex],
    *,
    jobs: int = 1,
    stage: TerrainStage = "connected",
    fields: MapFields | None = None,
) -> MapBatch[MapView]:
    """Generate early terrain on up to jobs CPU threads, yielding each finished view."""
    return MapBatch(_terrain_batch(seeds, jobs=jobs, stage=stage, fields=fields))


def surface_worlds(
    seeds: Iterable[SupportsIndex],
    *,
    jobs: int = 1,
    source: PathLike[str] | str | None = None,
    fields: MapFields | None = None,
) -> MapBatch[GeneratedVanillaShard]:
    """Yield complete surfaces in completion order with their input indices."""
    return MapBatch(
        _surface_world_batch(seeds, jobs=jobs, source=source, fields=fields)
    )


def vanilla_rooms(
    source: PathLike[str] | str,
    seeds: Iterable[Mapping[str, SupportsIndex]],
    *,
    jobs: int = 1,
    fields: MapFields | None = None,
) -> MapBatch[GeneratedVanillaRoom]:
    """Yield rooms generated from one configuration and per-shard seed mappings."""
    return MapBatch(_vanilla_room_batch(source, seeds, jobs=jobs, fields=fields))

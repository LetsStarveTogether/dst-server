"""Read, render and generate Don't Starve Together worlds on the host."""

from typing import Any, Literal, NotRequired, Self, TypedDict
lazy from collections.abc import Iterable, Sequence
lazy from os import PathLike

lazy from ._native import GenerationBatch as _GenerationBatch
lazy from ._native import (
    MapView,
    NativeJob,
    cave_story,
    cave_terrain,
    choose_layouts,
    choose_tasks,
    compare_generated,
    export_map_snapshots,
    read_image_origin,
    read_map,
    refresh_maps,
    surface_roads,
    surface_sites,
    surface_story,
    surface_terrain,
)
lazy from ._native import native_batch as _native_batch
lazy from ._native import start_surface as _start_surface
lazy from ._native import start_vanilla as _start_vanilla
lazy from ._native import story_batch as _story_batch
lazy from ._native import surface_world_batch as _surface_world_batch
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
    """Iterate by completion order. Use async with to await cleanup on early exit."""

    __slots__ = ("_batch",)

    def __init__(self, batch: _GenerationBatch[T]) -> None:
        self._batch = batch

    def __aiter__(self) -> Self:
        return self

    async def __anext__(self) -> tuple[int, T | Exception]:
        result = await self._batch.next()
        if result is None:
            raise StopAsyncIteration
        return result

    async def aclose(self) -> None:
        await self._batch.close()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.aclose()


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
    return await _single(generate_many((job,), fields=fields))


async def _single[T](batch: MapBatch[T]) -> T:
    async with batch:
        _, result = await anext(batch)
        if isinstance(result, Exception):
            raise result
        return result


async def generate_surface(
    seed: int,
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
    return await _single(MapBatch(batch))


async def generate_vanilla(
    source: PathLike[str] | str,
    *,
    seeds: dict[str, int] | None = None,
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
    return await _single(MapBatch(batch))


def surface_stories(seeds: Iterable[int], *, jobs: int = 1) -> MapBatch[dict[str, Any]]:
    """Build standard small, roadless surface story graphs on up to jobs CPU threads."""
    return MapBatch(_story_batch(seeds, jobs=jobs))


def surface_terrains(
    seeds: Iterable[int],
    *,
    jobs: int = 1,
    stage: TerrainStage = "connected",
    fields: MapFields | None = None,
) -> MapBatch[MapView]:
    """Generate early terrain on up to jobs CPU threads, yielding each finished view."""
    return MapBatch(_terrain_batch(seeds, jobs=jobs, stage=stage, fields=fields))


def surface_worlds(
    seeds: Iterable[int],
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
    seeds: Iterable[dict[str, int]],
    *,
    jobs: int = 1,
    fields: MapFields | None = None,
) -> MapBatch[GeneratedVanillaRoom]:
    """Yield rooms generated from one configuration and per-shard seed dictionaries."""
    return MapBatch(_vanilla_room_batch(source, seeds, jobs=jobs, fields=fields))

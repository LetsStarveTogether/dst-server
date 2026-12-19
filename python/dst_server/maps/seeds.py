"""Select seeds before generating complete worlds."""

from dataclasses import dataclass
from typing import Any, Literal, SupportsIndex
lazy from collections.abc import Callable, Iterable
lazy from heapq import heappush_max, heappushpop_max
lazy from inspect import isawaitable, iscoroutine
lazy from math import isfinite

from dst_server._records import Record, error
lazy from dst_server import _native
lazy from dst_server._native import GenerationExhaustedError

from ._api import (
    Berries,
    GeneratedShard,
    Grass,
    Location,
    MapBatch,
    MapFields,
    MapView,
    PrefabSwaps,
    Source,
    TerrainStage,
    Twigs,
    _generated_shard,
    _single,
)

type TaskSet = Literal["default", "classic", "cave_default"]
type StartingVariety = Literal["default", "classic", "highly random"]
type _Names = list[str] | tuple[str, ...]


@dataclass(frozen=True, slots=True)
class TaskSelection(Record):
    seed: int
    prefab_swaps: PrefabSwaps
    tasks: list[str]


@dataclass(frozen=True, slots=True)
class TaskLayouts(Record):
    id: str
    random_set_pieces: list[str]
    set_pieces: list[str]

    def has_layout(self, name: str) -> bool:
        return name in self.set_pieces or name in self.random_set_pieces

    def count_layout(self, name: str) -> int:
        return self.set_pieces.count(name) + self.random_set_pieces.count(name)


@dataclass(frozen=True, slots=True)
class LayoutSelection(Record):
    seed: int
    prefab_swaps: PrefabSwaps
    tasks: list[TaskLayouts]

    def has_task(self, task_id: str) -> bool:
        return any(task.id == task_id for task in self.tasks)

    def has_layout(self, name: str) -> bool:
        return any(task.has_layout(name) for task in self.tasks)

    def count_layout(self, name: str) -> int:
        return sum(task.count_layout(name) for task in self.tasks)


def _synchronous[T](value: T) -> T:
    if isawaitable(value):
        if iscoroutine(value):
            value.close()
        msg = "map callbacks must return synchronously"
        raise TypeError(msg)
    return value


def _boolean(result: object) -> bool:
    if isinstance(result, bool):
        return result
    _synchronous(result)
    msg = "search predicates must return a bool synchronously"
    raise TypeError(msg)


@dataclass(frozen=True, slots=True, kw_only=True)
class SeedFilter:
    """All conditions apply before the first terrain attempt."""

    tasks: _Names = ()
    assigned_layouts: _Names = ()
    grass: Grass | None = None
    twigs: Twigs | None = None
    berries: Berries | None = None
    accept: Callable[[LayoutSelection], bool] | None = None

    def _accept(self, level: dict[str, Any]) -> bool:
        return self.accept is None or _boolean(
            self.accept(LayoutSelection.from_dict(level))
        )


def choose_tasks(
    seed: SupportsIndex,
    *,
    task_set: TaskSet | None = None,
    starting_variety: StartingVariety | None = None,
) -> TaskSelection:
    return TaskSelection.from_dict(
        _native.choose_tasks(seed, task_set=task_set, starting_variety=starting_variety)
    )


def choose_layouts(
    seed: SupportsIndex,
    *,
    task_set: TaskSet | None = None,
    starting_variety: StartingVariety | None = None,
) -> LayoutSelection:
    return LayoutSelection.from_dict(
        _native.choose_layouts(
            seed, task_set=task_set, starting_variety=starting_variety
        )
    )


class SearchBatch[T](MapBatch[T]):
    """Search in parallel by default, retaining input indices for hits and errors.

    Compute costly scores in maps.select. The key for best runs on the event loop.
    """

    __slots__ = ()

    async def __anext__(self) -> tuple[int, T | Exception]:
        while True:
            index, value = await super().__anext__()
            if value is not None:
                return index, value

    async def best(
        self, limit: int, *, key: Callable[[T], float]
    ) -> list[tuple[int, T]]:
        """Keep the lowest scores in input tie order, skipping exhausted seeds."""
        if not isinstance(limit, int) or isinstance(limit, bool) or limit < 1:
            msg = "limit must be a positive integer"
            raise error(code="invalid", message=msg)
        hits: list[tuple[float, int, T]] = []
        async with self:
            async for index, value in self:
                if isinstance(value, GenerationExhaustedError):
                    continue
                if isinstance(value, Exception):
                    raise value
                score = _synchronous(key(value))
                if not isfinite(score):
                    msg = "scores must be finite"
                    raise error(code="invalid", message=msg)
                hit = score, index, value
                if len(hits) < limit:
                    heappush_max(hits, hit)
                else:
                    heappushpop_max(hits, hit)
        return [(index, value) for _, index, value in sorted(hits)]


def search(
    seeds: Iterable[SupportsIndex],
    *,
    task_set: TaskSet | None = None,
    starting_variety: StartingVariety | None = None,
    seed_filter: SeedFilter | None = None,
    concurrency: int | None = None,
) -> SearchBatch[int]:
    """Select seeds by their assigned level without generating terrain."""
    native = _native.search_batch(
        seeds,
        seed_filter or SeedFilter(),
        task_set=task_set,
        starting_variety=starting_variety,
        concurrency=concurrency,
    )
    return SearchBatch(native)


def _search_maps(
    seeds: Iterable[SupportsIndex],
    *,
    source: Source | None = None,
    location: Location = "surface",
    seed_filter: SeedFilter | None = None,
    placed_layouts: _Names = (),
    accept: Callable[[MapView], bool] | None = None,
    fields: MapFields | None = None,
    concurrency: int | None = None,
) -> SearchBatch[GeneratedShard]:
    """Search one stock shard. Only a successful generation reaches accept."""

    def match(shard: GeneratedShard) -> GeneratedShard | None:
        if accept is None or _boolean(accept(shard.map)):
            return shard
        return None

    return _select_maps(
        seeds,
        match,
        source=source,
        location=location,
        seed_filter=seed_filter,
        placed_layouts=placed_layouts,
        fields=fields,
        concurrency=concurrency,
    )


def _select_maps[T](
    seeds: Iterable[SupportsIndex],
    select: Callable[[GeneratedShard], T | None],
    *,
    source: Source | None = None,
    location: Location = "surface",
    seed_filter: SeedFilter | None = None,
    placed_layouts: _Names = (),
    fields: MapFields | None = None,
    concurrency: int | None = None,
) -> SearchBatch[T]:
    """Run in a generation worker. None skips a hit. Exceptions indicate failure."""

    def project(item: dict[str, Any]) -> T | None:
        return _synchronous(select(_generated_shard(item)))

    batch = _native.map_search_batch(
        seeds,
        seed_filter or SeedFilter(),
        placed_layouts,
        project,
        source=source,
        location=location,
        fields=fields,
        concurrency=concurrency,
    )

    return SearchBatch(batch)


async def preview(
    seed: SupportsIndex,
    *,
    location: Location = "surface",
    stage: TerrainStage | None = None,
    fields: MapFields | None = None,
) -> MapView:
    """Project terrain from the first attempt, before retrying failed generation."""
    return MapView(
        await _single(
            _native.preview_batch(
                (seed,), location=location, stage=stage, fields=fields
            )
        )
    )


def preview_many(
    seeds: Iterable[SupportsIndex],
    *,
    location: Location = "surface",
    stage: TerrainStage | None = None,
    fields: MapFields | None = None,
    concurrency: int | None = None,
) -> MapBatch[MapView]:
    """Preview first-attempt terrain in completion order."""
    return MapBatch(
        _native.preview_batch(
            seeds,
            location=location,
            stage=stage,
            fields=fields,
            concurrency=concurrency,
        ),
        MapView,
    )


@dataclass(frozen=True, slots=True)
class RoomNode(Record):
    id: str
    name: str
    template: str
    entrance: bool
    entrance_weight: int
    exit_weight: int


@dataclass(frozen=True, slots=True)
class RoomGraph(Record):
    task: str
    nodes: list[RoomNode]
    edges: list[list[int]]


@dataclass(frozen=True, slots=True)
class RegionLinks(Record):
    starting_task: str
    entrance_node: str
    final_node: str
    edges: list[list[str]]


@dataclass(frozen=True, slots=True)
class AddedRoom(Record):
    task: str
    node: int
    edge: int


@dataclass(frozen=True, slots=True)
class PlacedLayout(Record):
    task: str
    node: int
    name: str


@dataclass(frozen=True, slots=True)
class Decorations(Record):
    rooms: list[AddedRoom]
    placements: list[PlacedLayout]
    terrarium: PlacedLayout | None


@dataclass(frozen=True, slots=True)
class RegionStory(Record):
    graphs: list[RoomGraph]
    links: RegionLinks
    decorations: Decorations


@dataclass(frozen=True, slots=True)
class SurfaceStory(Record):
    seed: int
    prefab_swaps: PrefabSwaps
    mainland: RegionStory
    lunar: RegionStory
    bucket_order: list[int]


@dataclass(frozen=True, slots=True)
class CaveStory(Record):
    seed: int
    prefab_swaps: PrefabSwaps
    region: RegionStory
    bat_cave: PlacedLayout | None


@dataclass(frozen=True, slots=True)
class SurfaceRoads(Record):
    side: int
    paths: list[list[list[float]]]


@dataclass(frozen=True, slots=True)
class SitePosition(Record):
    id: str
    x: float
    y: float


@dataclass(frozen=True, slots=True)
class RegionBridge(Record):
    graph: RoomGraph
    external_edges: list[list[str]]


@dataclass(frozen=True, slots=True)
class SurfaceSites(Record):
    seed: int
    bridges: list[RegionBridge]
    sites: list[SitePosition]


async def surface_story(seed: SupportsIndex) -> SurfaceStory:
    return SurfaceStory.from_dict(await _native.surface_story(seed))


async def cave_story(seed: SupportsIndex) -> CaveStory:
    return CaveStory.from_dict(await _native.cave_story(seed))


async def surface_roads(seed: SupportsIndex) -> SurfaceRoads:
    return SurfaceRoads.from_dict(await _single(_native.surface_roads(seed)))


async def surface_sites(seed: SupportsIndex) -> SurfaceSites:
    return SurfaceSites.from_dict(await _single(_native.surface_sites(seed)))


def surface_stories(
    seeds: Iterable[SupportsIndex], *, concurrency: int | None = None
) -> MapBatch[SurfaceStory]:
    return MapBatch(
        _native.story_batch(seeds, concurrency=concurrency), SurfaceStory.from_dict
    )

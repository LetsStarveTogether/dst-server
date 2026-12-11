"""Select seeds before generating complete worlds."""

from dataclasses import dataclass
from typing import Literal, SupportsIndex
lazy from collections.abc import Iterable, Sequence

from dst_server._records import Record
lazy from dst_server import _native

from ._api import MapBatch, MapFields, MapView, TerrainStage, _single

type TaskSet = Literal["default", "classic", "cave_default"]
type StartingVariety = Literal["default", "classic", "highly random"]


@dataclass(frozen=True, slots=True)
class PrefabSwaps(Record):
    grass: str
    twigs: str
    berries: str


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


@dataclass(frozen=True, slots=True)
class LayoutSelection(Record):
    seed: int
    prefab_swaps: PrefabSwaps
    tasks: list[TaskLayouts]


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


class SeedSearch(MapBatch[int | None]):
    """Matching seeds and errors retain their original input indices."""

    __slots__ = ()

    async def __anext__(self) -> tuple[int, int | Exception]:
        while True:
            index, result = await super().__anext__()
            if result is not None:
                return index, result


def search(
    seeds: Iterable[SupportsIndex],
    *,
    task_set: TaskSet | None = None,
    required_tasks: Sequence[str] = (),
    required_layouts: Sequence[str] = (),
    concurrency: int | None = None,
) -> SeedSearch:
    """Yield matching seeds as they finish. Only test layouts after tasks match."""
    native = _native.search_batch(
        seeds,
        task_set=task_set,
        required_tasks=required_tasks,
        required_layouts=required_layouts,
        concurrency=concurrency,
    )
    return SeedSearch(native)


async def preview(
    seed: SupportsIndex,
    *,
    cave: bool = False,
    stage: TerrainStage | None = None,
    fields: MapFields | None = None,
) -> MapView:
    """Project terrain from the first attempt, before retrying failed generation."""
    return MapView(
        await _single(_native.terrain(seed, cave=cave, stage=stage, fields=fields))
    )


def preview_many(
    seeds: Iterable[SupportsIndex],
    *,
    concurrency: int | None = None,
    stage: TerrainStage | None = None,
    fields: MapFields | None = None,
) -> MapBatch[MapView]:
    """Preview first-attempt surfaces in completion order."""
    return MapBatch(
        _native.terrain_batch(
            seeds, concurrency=concurrency, stage=stage, fields=fields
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

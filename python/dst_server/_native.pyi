import builtins
from collections.abc import Awaitable, Callable, Iterable, Mapping, Sequence
from os import PathLike
from pathlib import Path
from typing import Any, Literal, SupportsIndex, Unpack, overload

from ._operations import _WireOutcome
from .assets import (
    AlphaMode,
    AudioFormat,
    BitmapFormat,
    Canvas,
    Facing,
    Frame,
    PixelFormat,
    RenderFormat,
    RenderVariant,
    Rgb,
)
from .client import Description, MethodDescription, Scope
from .config import (
    ClusterConfig,
    ClusterSettings,
    DeploymentOptions,
    Policy,
    RoomPreset,
)
from .events import GameEvent, _WireBatch
from .klei import KleiEndpoints, LobbyFilter, Platform, RoomFilter
from .klei import Region as KleiRegion
from .maps import (
    GenerateOptions,
    GridLayer,
    Link,
    Location,
    MapFields,
    MapLayer,
    Point,
    Source,
    TerrainStage,
    Tile,
    TilePatch,
)
from .maps.seeds import SeedFilter, StartingVariety, TaskSet
from .rooms import RoomInfo, RoomSchedule
from .saves import EntityFilter, KleiEncoding

DEFAULT_HISTORY_PAGE_SIZE: int
DEFAULT_LOG_TIMEOUT: float

class DstError(Exception):
    code: str
    message: str
    details: Any
    submitted: bool | None

class GenerationExhaustedError(DstError): ...

class Client:
    @staticmethod
    def connect(path: str | PathLike[str]) -> Awaitable[Client]: ...
    def call(
        self,
        method: str,
        arguments: Mapping[str, Any] | None = None,
        *,
        shard: str | None = None,
        timeout: float | None = None,
        typed: bool = False,
    ) -> Awaitable[Any]: ...
    def patch_config(
        self, settings: Configuration, *, timeout: float | None = None
    ) -> Awaitable[dict[str, Any]]: ...
    def describe(self) -> Awaitable[Description]: ...
    def subscribe(
        self, kind: Literal["logs", "lifecycle", "events"]
    ) -> Awaitable[Subscription]: ...
    def close(self) -> Awaitable[None]: ...

class Subscription:
    def next(self, max_items: int = 512) -> Awaitable[_WireBatch]: ...
    def next_history(
        self, max_items: int, filter: Mapping[str, object]
    ) -> Awaitable[dict[str, Any]]: ...
    def close(self) -> Awaitable[None]: ...

def describe(scope: Scope = "room") -> list[MethodDescription]: ...
def inspect(directory: str | PathLike[str]) -> dict[str, Any]: ...
def run_cli(arguments: list[str]) -> int: ...

class _OperationSnapshot:
    def tracked(self) -> _OperationSnapshot: ...
    @property
    def submitted(self) -> bool: ...
    @property
    def mutating(self) -> bool: ...
    @staticmethod
    def batch_options(
        mutating: bool,
        concurrency: int | None,
        stop_on_error: bool | None,
        timeout: float | None,
    ) -> tuple[int, bool]: ...

def _snapshot(value: Mapping[str, object], remote: bool) -> _OperationSnapshot: ...
def distance(a: Point, b: Point) -> float: ...
def map_migrations(
    source_id: str,
    source: list[dict[str, Any]],
    target_id: str,
    target: list[dict[str, Any]],
) -> list[Link]: ...

class Component:
    @property
    def area(self) -> int: ...
    @property
    def point(self) -> Point: ...

class Square:
    @property
    def tile(self) -> Tile: ...
    @property
    def side(self) -> int: ...

class LocationScore:
    @property
    def point(self) -> Point: ...
    @property
    def distances(self) -> list[float]: ...
    @property
    def total(self) -> float: ...

class Region:
    @property
    def area(self) -> int: ...
    def tiles(self) -> list[Tile]: ...
    def contains(self, point: Point) -> bool: ...
    def __and__(self, other: Region, /) -> Region: ...
    def __or__(self, other: Region, /) -> Region: ...
    def __sub__(self, other: Region, /) -> Region: ...
    def boundary(self) -> Region: ...
    def components(self) -> list[Component]: ...
    def component(self, point: Point) -> Region: ...
    def largest_square(self) -> Square | None: ...
    def distances(self) -> DistanceField: ...
    def walking(
        self, through: Region, *, links: Sequence[Link] = ...
    ) -> DistanceField: ...
    def best(
        self, fields: Sequence[DistanceField], *, weights: Sequence[float] | None = None
    ) -> LocationScore | None: ...

class DistanceField:
    def at(self, point: Point) -> float | None: ...
    def within(self, maximum: float, *, minimum: float = 0) -> Region: ...

class MapView:
    @property
    def width(self) -> int: ...
    @property
    def height(self) -> int: ...
    @property
    def origin(self) -> dict[str, Any]: ...
    @property
    def tile_names(self) -> dict[int, str]: ...
    @property
    def tiles(self) -> bytes: ...
    @property
    def roads(self) -> dict[int, dict[str, Any]] | None: ...
    @property
    def topology(self) -> Any: ...
    @property
    def adjacency(self) -> Any: ...
    def grid(self, name: GridLayer) -> bytes | None: ...
    def world_to_tile(self, point: Point) -> Tile: ...
    def tile_to_world(self, tile: Tile) -> Point: ...
    def tile_at(self, point: Point) -> int: ...
    def land(self) -> Region: ...
    def ocean(self) -> Region: ...
    def terrain(self, names: Sequence[str]) -> Region: ...
    def points(self, points: Sequence[Point] | str) -> Region: ...
    def road_region(self) -> Region: ...
    def rooms(self) -> list[dict[str, Any]]: ...
    def room_at(self, point: Point) -> dict[str, Any] | None: ...
    def room_region(self, ids: Sequence[int]) -> Region: ...
    def sites(self, name: str) -> list[Point]: ...
    def passages(self, name: str) -> list[Link]: ...
    def nearest(self, a: str, b: str) -> list[dict[str, Any]] | None: ...
    def entities(self, prefab: str) -> list[dict[str, Any]]: ...
    def count(self, prefab: str, *, within: Region | None = None) -> int: ...
    def near(self, a: str, b: str, radius: float) -> bool: ...
    def count_within(self, center: Point, prefab: str, radius: float) -> int: ...
    def links(self, prefab: str) -> list[list[dict[str, Any]]]: ...
    def encode(self, format: Literal["cbor", "json"]) -> Awaitable[bytes]: ...
    def to_dict(self) -> dict[str, Any]: ...
    def render(
        self,
        format: Literal["png", "webp", "svg"],
        *,
        scale: int | None = None,
        layers: list[MapLayer] | tuple[MapLayer, ...] | None = None,
        exclude: list[MapLayer] | tuple[MapLayer, ...] | None = None,
        prefabs: list[str] | tuple[str, ...] | None = None,
        patch: TilePatch | None = None,
        embed_map: bool = False,
    ) -> Awaitable[bytes]: ...
    def compare(
        self, other: MapView, *, fields: MapFields | None = None
    ) -> Awaitable[dict[str, Any]]: ...
    def compare_terrain_region(
        self, other: MapView, region: Mapping[str, Sequence[int]]
    ) -> Awaitable[dict[str, Any]]: ...

class GameEngine:
    def __init__(
        self,
        install: str | PathLike[str],
        *,
        stage: Literal["after_startup", "at_generation"] | None = None,
        timeout: float | None = None,
    ) -> None: ...
    @property
    def install(self) -> Path: ...
    @property
    def stage(self) -> Literal["after_startup", "at_generation"]: ...
    @property
    def timeout(self) -> float: ...

class Generator:
    def __init__(self, defaults: GenerateOptions) -> None: ...
    def generate_many(
        self,
        source: Iterable[GenerateOptions],
        *,
        concurrency: int | None = None,
    ) -> GenerationBatch[dict[str, dict[str, Any]]]: ...

class GenerationBatch[T]:
    def claim_input(self) -> bool: ...
    def next(self) -> Awaitable[tuple[int, T | Exception] | None]: ...
    def acknowledge(self) -> None: ...
    def close(self) -> Awaitable[None]: ...

def search_batch(
    seeds: Iterable[SupportsIndex],
    filter: SeedFilter,
    *,
    task_set: TaskSet | None = None,
    starting_variety: StartingVariety | None = None,
    concurrency: int | None = None,
) -> GenerationBatch[int | None]: ...
def map_search_batch[T](
    seeds: Iterable[SupportsIndex],
    filter: SeedFilter,
    placed_layouts: Sequence[str],
    select: Callable[[dict[str, Any]], T | None],
    *,
    source: Source | None,
    location: Location,
    fields: MapFields | None = None,
    concurrency: int | None = None,
) -> GenerationBatch[T | None]: ...
def story_batch(
    seeds: Iterable[SupportsIndex], *, concurrency: int | None = None
) -> GenerationBatch[dict[str, Any]]: ...
def preview_batch(
    seeds: Iterable[SupportsIndex],
    *,
    location: Location,
    concurrency: int | None = None,
    stage: TerrainStage | None = None,
    fields: MapFields | None = None,
) -> GenerationBatch[MapView]: ...
def read_image_origin(
    source: str | PathLike[str] | bytes,
) -> Awaitable[dict[str, Any]]: ...
def read_map(
    source: str | PathLike[str] | bytes | ImportedCluster,
    *,
    shard: str | None = None,
    snapshot: int | None = None,
    fields: MapFields | None = None,
) -> Awaitable[MapView]: ...
def refresh_maps(
    room: str | PathLike[str],
    *,
    fields: MapFields | None = None,
    timeout: float | None = None,
    snapshots: str | PathLike[str] | None = None,
) -> Awaitable[dict[str, MapView]]: ...
def start_export(
    save: Save,
    selected: Sequence[Mapping[str, Any]],
    destination: str | PathLike[str],
) -> GenerationBatch[None]: ...
def compare_generated(
    left: str | PathLike[str] | bytes, right: str | PathLike[str] | bytes
) -> Awaitable[dict[str, list[str]]]: ...
def choose_tasks(
    seed: SupportsIndex,
    *,
    task_set: TaskSet | None = None,
    starting_variety: StartingVariety | None = None,
) -> dict[str, Any]: ...
def surface_story(seed: SupportsIndex) -> Awaitable[dict[str, Any]]: ...
def cave_story(seed: SupportsIndex) -> Awaitable[dict[str, Any]]: ...
def surface_roads(seed: SupportsIndex) -> GenerationBatch[dict[str, Any]]: ...
def surface_sites(seed: SupportsIndex) -> GenerationBatch[dict[str, Any]]: ...
def choose_layouts(
    seed: SupportsIndex,
    *,
    task_set: TaskSet | None = None,
    starting_variety: StartingVariety | None = None,
) -> dict[str, Any]: ...

class Configuration:
    def __init__(self, model: str, values: Mapping[str, Any]) -> None: ...
    def validate(self) -> None: ...
    def dump(
        self, *, defaults: bool = False, secrets: bool = False
    ) -> dict[str, Any]: ...
    @staticmethod
    def parse(model: str, source: str, *, kind: str | None = None) -> Configuration: ...
    @staticmethod
    def from_file(model: str, source: str | PathLike[str]) -> Configuration: ...
    @staticmethod
    def from_dir(
        source: str | PathLike[str],
        *,
        world_kinds: dict[str, str] | None = None,
        level_kinds: dict[str, str] | None = None,
    ) -> Configuration: ...
    @staticmethod
    def from_files(files: dict[str, bytes]) -> Configuration: ...
    def render(self, *, multi_shard: bool | None = None) -> str: ...
    def to_files(self) -> dict[str, bytes]: ...
    def save(
        self, directory: str | PathLike[str], *, replace_permissions: bool = False
    ) -> list[Path]: ...
    @staticmethod
    def compose(parts: Sequence[Configuration]) -> Configuration: ...
    def build(
        self,
        *,
        token: str | None = None,
        cluster_key: str | None = None,
        settings: ClusterSettings | None = None,
    ) -> Configuration: ...

MAX_ROOM_SLOT: int

class Room:
    def __init__(
        self,
        *,
        number: int,
        cluster: ClusterConfig,
        template: str | None = None,
        policy: Policy | None = None,
        deployment: DeploymentOptions | None = None,
    ) -> None: ...
    @property
    def number(self) -> int: ...
    @property
    def cluster(self) -> ClusterConfig: ...
    def public_info(self, address: str | None = None) -> RoomInfo: ...
    def to_dict(self) -> dict[str, Any]: ...
    def _spec(self) -> dict[str, Any]: ...
    def get(self, pointer: str = "") -> Any: ...
    def with_field(self, pointer: str, value: Any) -> Room: ...
    def without_field(self, pointer: str) -> Room: ...
    def edit_fields(
        self,
        changes: Sequence[tuple[str, Any] | list[Any]] | None = None,
        *,
        unset: Sequence[str] | None = None,
    ) -> Room: ...

class RoomStore:
    def __init__(
        self,
        root: str | PathLike[str],
        *,
        quadlet_dir: str | PathLike[str] | None = None,
    ) -> None: ...
    @property
    def root(self) -> Path: ...
    def path(self, number: int) -> Path: ...
    def numbers(self) -> builtins.list[int]: ...
    def load(self, number: int) -> Room: ...
    def list(self) -> builtins.list[Room]: ...
    def save(self, room: Room) -> builtins.list[Path]: ...
    def save_policy(self, room: Room) -> None: ...

class Catalog:
    def __init__(self, value: Mapping[str, Any] | None = None) -> None: ...
    @staticmethod
    def lst() -> Catalog: ...
    def template_names(self) -> list[str]: ...
    def preset_names(self) -> list[str]: ...
    def preset(self, name: str) -> RoomPreset: ...
    def room_numbers(self) -> list[int]: ...
    def build_template(
        self,
        name: str,
        *,
        number: int | None = None,
        token: str | None = None,
        cluster_key: str | None = None,
        settings: ClusterSettings | None = None,
    ) -> ClusterConfig: ...
    def fleet_room(
        self, number: int, *, token: str | None = None, cluster_key: str | None = None
    ) -> Room: ...
    def room_name(self, number: int) -> str: ...
    def room_schedule(self, number: int) -> RoomSchedule | None: ...

def build_bundle(
    source: str | PathLike[str], output: str | PathLike[str]
) -> dict[str, Any]: ...
def verify_bundle(
    path: str | PathLike[str], *, source: str | PathLike[str] | None = None
) -> dict[str, Any]: ...
def generate_components(directory: str | PathLike[str]) -> str: ...
def generate_modutil(path: str | PathLike[str]) -> str: ...
def parse_component(
    source: str, filename: str, class_name: str, folder_name: str
) -> tuple[list[str], list[str]]: ...
def parse_modutil(source: str, filename: str) -> list[str]: ...
def parse_lua_literal(source: str) -> Any: ...
def parse_lua_return_table(source: str) -> dict[str, Any]: ...
def render_lua_literal(value: Any) -> str: ...

class RemoteHost:
    def __init__(
        self,
        node: str,
        host: str,
        port: int,
        *,
        ca: str | PathLike[str],
        cert: str | PathLike[str],
        key: str | PathLike[str],
        server_name: str | None = None,
        connect_timeout: float | None = None,
        command_timeout: float | None = None,
    ) -> None: ...
    @property
    def node(self) -> str: ...
    def list(self) -> Awaitable[builtins.list[_WireOutcome[dict[str, Any]]]]: ...
    def operate(self, number: int, snapshot: _OperationSnapshot) -> Awaitable[Any]: ...
    def deploy(self, number: int) -> Awaitable[dict[str, Any]]: ...
    def history_page(
        self, request: Mapping[str, object], timeout: float | None = None
    ) -> Awaitable[dict[str, Any]]: ...
    def export(
        self,
        number: int,
        *,
        require_stopped: bool = False,
        client_compatible: bool = False,
        compression_level: int | None = None,
    ) -> Awaitable[ClusterArchive]: ...

class Host:
    def __init__(
        self,
        root: str | PathLike[str],
        quadlet_dir: str | PathLike[str] | None = None,
        *,
        systemctl: str | PathLike[str] | None = None,
        journalctl: str | PathLike[str] | None = None,
        user: bool = False,
        command_timeout: float | None = None,
        log_timeout: float | None = None,
        port_start: int | None = None,
        port_end: int | None = None,
    ) -> None: ...
    @property
    def user(self) -> bool: ...
    @property
    def rooms(self) -> RoomStore: ...
    def is_managed(self, number: int) -> bool: ...
    def units(self, number: int) -> builtins.list[str]: ...
    def list(self) -> Awaitable[builtins.list[_WireOutcome[dict[str, Any]]]]: ...
    def load(self, number: int) -> Awaitable[Room]: ...
    def export(
        self,
        number: int,
        *,
        require_stopped: bool = False,
        client_compatible: bool = False,
        compression_level: int | None = None,
    ) -> Awaitable[ClusterArchive]: ...
    def create(self, definition: Room) -> Awaitable[Room]: ...
    def replace_config(
        self, number: int, source: Configuration
    ) -> Awaitable[ClusterConfig]: ...
    def patch_config(self, number: int, settings: Configuration) -> Awaitable[None]: ...
    def operate(self, number: int, snapshot: _OperationSnapshot) -> Awaitable[Any]: ...
    def provision(
        self,
        definitions: Sequence[Room],
        concurrency: int,
        stop_on_error: bool,
        timeout: float | None,
    ) -> tuple[Awaitable[builtins.list[_WireOutcome[Room]]], Callable[[], None]]: ...
    def connect(self, number: int) -> Awaitable[Client]: ...
    def history_page(
        self, request: Mapping[str, object], timeout: float | None = None
    ) -> Awaitable[dict[str, Any]]: ...
    def journal(
        self,
        numbers: Sequence[int],
        request: Mapping[str, Any],
        timeout: float | None = None,
    ) -> Awaitable[dict[str, Any]]: ...
    def follow_journal(
        self, numbers: Sequence[int], request: Mapping[str, Any]
    ) -> Awaitable[JournalStream]: ...

def parse_room_data(source: str) -> dict[str, object]: ...
def parse_room_progress(
    data: str | None, season: str | None = None
) -> dict[str, Any]: ...
def set_default_proxy(proxy: str | None = None) -> None: ...

class KleiClient:
    def __init__(
        self,
        access_token: str | None = None,
        *,
        endpoints: KleiEndpoints | None = None,
        proxy: str | None = None,
        branch: str | None = None,
        regions: Sequence[KleiRegion] | None = None,
        platforms: Sequence[Platform] | None = None,
        timeout: float | None = None,
        connect_timeout: float | None = None,
        max_response_bytes: int | None = None,
        lobby_concurrency: int | None = None,
        room_concurrency: int | None = None,
    ) -> None: ...
    def get_latest_build(
        self, *, branch: str | None = None, timeout: float | None = None
    ) -> Awaitable[int]: ...
    def get_versions(
        self, *, timeout: float | None = None
    ) -> Awaitable[list[dict[str, Any]]]: ...
    def get_version_summary(
        self, *, branch: str | None = None, timeout: float | None = None
    ) -> Awaitable[dict[str, Any]]: ...
    def get_regions(self, *, timeout: float | None = None) -> Awaitable[list[str]]: ...
    def get_lobby(
        self,
        region: KleiRegion,
        platform: Platform | None = None,
        *,
        timeout: float | None = None,
    ) -> Awaitable[dict[str, Any]]: ...
    def get_room(
        self, row_id: str, region: KleiRegion, *, timeout: float | None = None
    ) -> Awaitable[dict[str, Any] | None]: ...
    def get_lobbies(
        self,
        *,
        regions: Sequence[KleiRegion] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> Awaitable[list[dict[str, Any]]]: ...
    def get_rooms(
        self,
        rooms: list[dict[str, Any]],
        *,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> Awaitable[list[dict[str, Any]]]: ...
    def discover_rooms(
        self,
        *,
        regions: Sequence[KleiRegion] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> Awaitable[dict[str, Any]]: ...
    def search_lobbies(
        self,
        *,
        filter: LobbyFilter | None = None,
        regions: Sequence[KleiRegion] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> Awaitable[dict[str, Any]]: ...
    def search_rooms(
        self,
        *,
        filter: RoomFilter | None = None,
        regions: Sequence[KleiRegion] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> Awaitable[dict[str, Any]]: ...

LOG_RECORD_BYTES: int
LOG_OUTPUT_BYTES: int
NETDATA_LIMIT: int
NETDATA_CONCURRENCY: int

class LogProcessError(DstError):
    command: list[str]
    returncode: int
    diagnostics: str
    diagnostics_truncated: bool

class JournalCursorError(DstError):
    cursor: str

class JournalLogs:
    def __init__(
        self,
        executable: str | PathLike[str],
        max_record_bytes: int,
        max_output_bytes: int,
        user: bool = False,
    ) -> None: ...
    def query(
        self,
        units: Sequence[str] | None,
        request: Mapping[str, Any],
        timeout: float,
    ) -> Awaitable[dict[str, Any]]: ...
    def follow(
        self, units: Sequence[str] | None, request: Mapping[str, Any]
    ) -> Awaitable[JournalStream]: ...

class JournalStream:
    @property
    def pid(self) -> int: ...
    @property
    def diagnostics(self) -> str: ...
    @property
    def diagnostics_truncated(self) -> bool: ...
    def next(self) -> Awaitable[dict[str, Any] | None]: ...
    def close(self) -> Awaitable[None]: ...

class NetdataLogs:
    def __init__(
        self,
        executable: str | PathLike[str],
        stock_config: str | PathLike[str],
        config: str | PathLike[str],
        concurrency: int,
        max_record_bytes: int,
        max_output_bytes: int,
    ) -> None: ...
    def search(
        self, request: Mapping[str, Any], timeout: float
    ) -> Awaitable[dict[str, Any]]: ...
    def query(
        self, request: Mapping[str, Any], timeout: float
    ) -> Awaitable[dict[str, Any]]: ...

def reconcile_history(
    records: list[dict[str, Any]],
    projections: list[tuple[dict[str, Any], dict[str, Any]]],
) -> bool: ...
def get_player_stats(
    hosts: list[tuple[str, Host | RemoteHost]],
    survivor_id: str,
    options: Mapping[str, object],
) -> Awaitable[dict[str, Any]]: ...
def read_activity(
    host: Host | RemoteHost, number: int, options: Mapping[str, object]
) -> Awaitable[dict[str, Any]]: ...
def backup_activity(
    host: Host | RemoteHost, number: int, destination: str | PathLike[str]
) -> Awaitable[None]: ...
def restore_activity(
    host: Host, number: int, source: str | PathLike[str]
) -> Awaitable[None]: ...
def event_capture(name: str) -> tuple[bool, list[str]]: ...
def event_names() -> list[str]: ...
def validate_event(value: object) -> GameEvent: ...
def validate_coverage(value: object) -> None: ...
def normalize_event_filter(value: Mapping[str, object]) -> dict[str, Any]: ...
def decode_room_message(
    message: object, unit: str, user: bool, uid: str | None
) -> dict[str, Any] | None: ...
def event_userid_fields(name: str) -> list[str]: ...

class ClusterArchive:
    def __init__(self, filename: str, stream: Any) -> None: ...
    @property
    def filename(self) -> str: ...
    @property
    def stream(self) -> Any: ...
    def close(self) -> None: ...
    def save(self, path: str | PathLike[str]) -> Awaitable[None]: ...
    def start_upload(
        self,
        *,
        bucket: str | None = None,
        endpoint: str | None = None,
        proxy: str | None = None,
        region: str | None = None,
        access_key_id: str | None = None,
        secret_access_key: str | None = None,
        session_token: str | None = None,
        object_prefix: str = "",
        url_prefix: str | None = None,
    ) -> ArchiveUpload: ...

class ArchiveUpload:
    def wait(self) -> Awaitable[dict[str, Any]]: ...
    def cancel(self) -> Awaitable[str | None]: ...

def export_archive(
    rooms: RoomStore,
    number: int,
    *,
    options: Mapping[str, Any] | None = None,
    compression_level: int | None = None,
) -> Awaitable[ClusterArchive]: ...

class Save:
    @staticmethod
    def open(source: str | PathLike[str]) -> Awaitable[Save]: ...
    @staticmethod
    def from_files(files: Mapping[str, bytes]) -> Save: ...
    @property
    def shards(self) -> list[str]: ...
    def config(self) -> Configuration: ...
    def has_worlds(self) -> bool: ...
    def active_session(self, shard: str) -> str | None: ...
    def list_snapshots(self, shard: str) -> list[dict[str, Any]]: ...
    def read_map(
        self,
        shard: str,
        *,
        snapshot: int | None = None,
        fields: MapFields | None = None,
    ) -> Awaitable[MapView]: ...
    def read_snapshot(
        self,
        selected: Mapping[str, Any],
        *,
        fields: MapFields | None = None,
    ) -> Awaitable[MapView]: ...
    def inspect(self) -> Awaitable[dict[str, Any]]: ...
    def inspect_world(
        self, shard: str, *, snapshot: int | None = None
    ) -> Awaitable[dict[str, Any]]: ...
    def list_players(
        self, shard: str | None = None, *, include_raw: bool = False
    ) -> Awaitable[list[dict[str, Any]]]: ...
    def query_entities(
        self,
        shard: str,
        *,
        snapshot: int | None = None,
        **filters: Unpack[EntityFilter],
    ) -> Awaitable[dict[str, Any]]: ...

def decode_klei(data: bytes) -> Awaitable[tuple[KleiEncoding, bytes]]: ...
def encode_klei(
    payload: bytes, *, encoding: KleiEncoding = "klei_1d"
) -> Awaitable[bytes]: ...
def parse_world(data: bytes) -> Awaitable[dict[str, Any]]: ...
def parse_world_entities(
    data: bytes, **filters: Unpack[EntityFilter]
) -> Awaitable[dict[str, Any]]: ...
def parse_player(
    data: bytes, *, include_raw: bool = False
) -> Awaitable[dict[str, Any]]: ...
def inspect_save(source: str | PathLike[str]) -> Awaitable[dict[str, Any]]: ...
def inspect_world(
    source: str | PathLike[str],
    *,
    shard: str | None = None,
    snapshot: int | None = None,
) -> Awaitable[dict[str, Any]]: ...
def list_players(
    source: str | PathLike[str],
    *,
    shard: str | None = None,
    include_raw: bool = False,
) -> Awaitable[list[dict[str, Any]]]: ...
def query_entities(
    source: str | PathLike[str],
    *,
    shard: str | None = None,
    snapshot: int | None = None,
    **filters: Unpack[EntityFilter],
) -> Awaitable[dict[str, Any]]: ...

class ImportedCluster:
    def config(self) -> Configuration: ...
    @property
    def files(self) -> list[str]: ...
    def read_file(self, path: str | PathLike[str]) -> bytes: ...
    def save(self, destination: str | PathLike[str]) -> Awaitable[None]: ...
    def restore(
        self,
        destination: str | PathLike[str],
        *,
        level: Literal["data", "runtime", "all"] = "runtime",
    ) -> Awaitable[Configuration]: ...

def import_archive(
    source: str | PathLike[str] | ClusterArchive,
) -> Awaitable[ImportedCluster]: ...

MAX_PUBLISHED_FILES: int

class SteamClient:
    def __init__(
        self,
        *,
        endpoint: str | None = None,
        proxy: str | None = None,
        timeout: float | None = None,
        request_timeout: float | None = None,
        connect_timeout: float | None = None,
    ) -> None: ...
    def get_published_file_details(
        self,
        ids: Sequence[int],
        *,
        timeout: float | None = None,
        request_timeout: float | None = None,
    ) -> Awaitable[list[dict[str, Any]]]: ...

class PoCatalog:
    @staticmethod
    def parse(source: str) -> PoCatalog: ...
    def __len__(self) -> int: ...
    def get(self, msgctxt: str) -> dict[str, Any] | None: ...
    def translate(self, msgctxt: str) -> str | None: ...
    def search(
        self, query: str = "", *, prefix: str | None = None, limit: int | None = None
    ) -> list[dict[str, Any]]: ...

class AssetStore:
    @staticmethod
    def open(source: str | PathLike[str]) -> Awaitable[AssetStore]: ...
    @property
    def info(self) -> dict[str, Any]: ...
    @property
    def build_version(self) -> str | None: ...
    def is_stale(self) -> bool: ...
    def contains(self, path: str) -> bool: ...
    def entry(self, path: str) -> dict[str, Any] | None: ...
    def list(
        self,
        *,
        prefix: str | None = None,
        glob: str | None = None,
        extension: str | None = None,
        limit: int | None = None,
    ) -> builtins.list[dict[str, Any]]: ...
    def read(self, path: str) -> Awaitable[bytes]: ...
    def read_text(self, path: str) -> Awaitable[str]: ...
    def extract(
        self,
        destination: str | PathLike[str],
        *,
        prefix: str | None = None,
        glob: str | None = None,
        extension: str | None = None,
        limit: int | None = None,
        overwrite: bool = False,
        convert_tex: bool = False,
        slice_atlases: bool = False,
        format: BitmapFormat = "png",
    ) -> Awaitable[dict[str, Any]]: ...
    def find_atlas_element(self, element: str) -> Awaitable[dict[str, Any] | None]: ...
    def read_po(self, locale: str = "chinese_s") -> Awaitable[PoCatalog]: ...
    def read_recipes(self) -> Awaitable[dict[str, dict[str, Any]]]: ...
    def read_tech_tree(self) -> Awaitable[dict[str, Any]]: ...
    def read_loot_tables(self) -> Awaitable[dict[str, dict[str, Any]]]: ...
    def read_skins(self) -> Awaitable[dict[str, dict[str, Any]]]: ...
    def read_scrapbook(self) -> Awaitable[dict[str, dict[str, Any]]]: ...
    def read_characters(self) -> Awaitable[builtins.list[str]]: ...
    def read_loading_screens(self) -> Awaitable[dict[str, dict[str, Any]]]: ...
    def catalog(self) -> Awaitable[dict[str, Any]]: ...
    def search(
        self,
        query: str,
        *,
        kind: str | None = None,
        limit: int | None = None,
    ) -> Awaitable[builtins.list[dict[str, Any]]]: ...
    def render(
        self,
        key: str,
        *,
        variant: RenderVariant = "auto",
        state: str | None = None,
        clip: str | None = None,
        frame: Frame = 0,
        canvas: Canvas = "native",
        format: RenderFormat = "png",
        backdrop: Rgb | None = None,
    ) -> Awaitable[bytes]: ...
    def inspect_audio(self, bank: str) -> Awaitable[dict[str, Any]]: ...
    def transcode_audio(
        self,
        bank: str,
        subsound: int | str,
        *,
        format: AudioFormat = "wav",
        bitrate: int | None = None,
    ) -> Awaitable[bytes]: ...
    def extract_audio(
        self,
        bank: str,
        destination: str | PathLike[str],
        *,
        format: AudioFormat = "wav",
        bitrate: int | None = None,
        overwrite: bool = False,
    ) -> Awaitable[dict[str, Any]]: ...

def inspect_ktex(data: bytes | bytearray) -> dict[str, Any]: ...
def ktex_to_bitmap(
    data: bytes,
    *,
    format: BitmapFormat = "png",
    mipmap: int | None = None,
    alpha: AlphaMode = "unpremultiply",
    backdrop: Rgb | None = None,
    flip_y: bool = True,
) -> Awaitable[bytes]: ...
def bitmap_to_ktex(
    data: bytes,
    *,
    format: PixelFormat = "dxt5",
    generate_mipmaps: bool = True,
    premultiply_alpha: bool = True,
    flip_y: bool = True,
) -> Awaitable[bytes]: ...
def parse_atlas(xml: str) -> dict[str, Any]: ...
def render_atlas_xml(atlas: Mapping[str, Any]) -> str: ...
@overload
def slice_atlas(
    xml: str,
    tex_bytes: bytes,
    *,
    element: str,
    format: BitmapFormat = "png",
    mipmap: int | None = None,
    alpha: AlphaMode = "unpremultiply",
    backdrop: Rgb | None = None,
    flip_y: bool = True,
) -> Awaitable[bytes]: ...
@overload
def slice_atlas(
    xml: str,
    tex_bytes: bytes,
    *,
    element: None = None,
    format: BitmapFormat = "png",
    mipmap: int | None = None,
    alpha: AlphaMode = "unpremultiply",
    backdrop: Rgb | None = None,
    flip_y: bool = True,
) -> Awaitable[dict[str, bytes]]: ...
@overload
def slice_atlas(
    xml: str,
    tex_bytes: bytes,
    *,
    element: str | None = None,
    format: BitmapFormat = "png",
    mipmap: int | None = None,
    alpha: AlphaMode = "unpremultiply",
    backdrop: Rgb | None = None,
    flip_y: bool = True,
) -> Awaitable[bytes | dict[str, bytes]]: ...
def pack_atlas(
    inputs: Mapping[str, bytes],
    texture_name: str,
    *,
    max_size: int | None = None,
    padding: int | None = None,
    half_texel_inset: bool = True,
    format: PixelFormat = "dxt5",
    generate_mipmaps: bool = True,
    premultiply_alpha: bool = True,
    flip_y: bool = True,
) -> Awaitable[tuple[str, bytes, dict[str, Any]]]: ...
def inspect_anim(
    build_zip: bytes, *, anim_zip: bytes | None = None
) -> Awaitable[dict[str, Any]]: ...
def render_anim(
    build_zip: bytes,
    *,
    anim_zip: bytes | None = None,
    textures: bytes | None = None,
    clip: str | None = None,
    bank: str | None = None,
    frame: Frame = 0,
    facing: Facing = "down",
    scale: float = 1.0,
    padding: int = 16,
    canvas: Canvas = "native",
    format: RenderFormat = "png",
    backdrop: Rgb | None = None,
    hide_layers: list[str] | tuple[str, ...] | None = None,
    hide_symbols: list[str] | tuple[str, ...] | None = None,
) -> Awaitable[bytes]: ...
def parse_recipes(source: str) -> dict[str, dict[str, Any]]: ...
def parse_tech_tree(constants: str, tuning: str) -> dict[str, Any]: ...
def parse_loot_tables(source_path: str, source: str) -> dict[str, dict[str, Any]]: ...
def parse_skins(prefabs: str, clothing: str) -> dict[str, dict[str, Any]]: ...
def parse_scrapbook(source: str) -> dict[str, dict[str, Any]]: ...
def parse_characters(source: str) -> list[str]: ...
def parse_loading_screens(source: str) -> dict[str, dict[str, Any]]: ...
def extract_scripts(
    source: str | PathLike[str],
    output: str | PathLike[str],
    *,
    overwrite: bool = False,
    strip_sdk_bundle: bool = True,
    include_non_lua: bool = True,
) -> Awaitable[dict[str, Any]]: ...
def inspect_fsb(data: bytes | bytearray) -> dict[str, Any]: ...
def transcode_fsb(
    data: bytes,
    subsound: int | str,
    *,
    format: AudioFormat = "wav",
    bitrate: int | None = None,
) -> Awaitable[bytes]: ...
def extract_fsb(
    source: bytes | str | PathLike[str],
    destination: str | PathLike[str],
    *,
    format: AudioFormat = "wav",
    bitrate: int | None = None,
    overwrite: bool = False,
) -> Awaitable[dict[str, Any]]: ...

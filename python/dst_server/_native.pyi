import builtins
from collections.abc import Awaitable, Callable, Iterable, Mapping, Sequence
from os import PathLike
from pathlib import Path
from typing import Any, Literal, SupportsIndex

from ._history import _Profile
from ._operations import _WireOutcome
from .config import (
    ClusterConfig,
    ClusterSettings,
    DeploymentOptions,
    Policy,
    RoomPreset,
)
from .events import GameEvent
from .events import _WireBatch as SubscriptionBatch
from .klei import KleiEndpoints, LobbyFilter, Platform, Region, RoomFilter
from .maps import GenerateOptions, GridLayer, MapFields, MapLayer, TerrainStage
from .maps.seeds import StartingVariety, TaskSet
from .rooms import RoomInfo, RoomSchedule

DEFAULT_HISTORY_PAGE_SIZE: int
DEFAULT_LOG_TIMEOUT: float

class DstError(Exception):
    code: str
    message: str
    details: Any
    submitted: bool | None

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
    ) -> Awaitable[None]: ...
    def describe(self) -> Awaitable[dict[str, Any]]: ...
    def subscribe(
        self, kind: Literal["logs", "lifecycle", "events"]
    ) -> Awaitable[Subscription]: ...
    def close(self) -> Awaitable[None]: ...

class Subscription:
    def next(self, max_items: int = 512) -> Awaitable[SubscriptionBatch]: ...
    def next_history(
        self, max_items: int, filter: Mapping[str, object]
    ) -> Awaitable[dict[str, Any]]: ...
    def close(self) -> Awaitable[None]: ...

def describe(scope: Literal["room", "shard"] = "room") -> list[dict[str, Any]]: ...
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
    def entities(self, prefab: str) -> list[dict[str, Any]] | None: ...
    def encode(self, format: Literal["cbor", "json"]) -> Awaitable[bytes]: ...
    def to_dict(self) -> dict[str, Any]: ...
    def render(
        self,
        format: Literal["svg", "png", "jpeg", "jpg"],
        *,
        scale: int | None = None,
        layers: list[MapLayer] | tuple[MapLayer, ...] | None = None,
        exclude: list[MapLayer] | tuple[MapLayer, ...] | None = None,
        prefabs: list[str] | tuple[str, ...] | None = None,
        options: Mapping[str, Any] | bytes | None = None,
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
    def next(self) -> Awaitable[tuple[int, T | Exception] | None]: ...
    def acknowledge(self) -> None: ...
    def close(self) -> Awaitable[None]: ...

def search_batch(
    seeds: Iterable[SupportsIndex],
    *,
    task_set: TaskSet | None = None,
    required_tasks: Sequence[str],
    required_layouts: Sequence[str],
    concurrency: int | None = None,
) -> GenerationBatch[int | None]: ...
def story_batch(
    seeds: Iterable[SupportsIndex], *, concurrency: int | None = None
) -> GenerationBatch[dict[str, Any]]: ...
def terrain_batch(
    seeds: Iterable[SupportsIndex],
    *,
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
    room: str | PathLike[str] | Save,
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
def terrain(
    seed: SupportsIndex,
    *,
    cave: bool,
    stage: TerrainStage | None = None,
    fields: MapFields | None = None,
) -> GenerationBatch[MapView]: ...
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
    def edit(self, pointer: str, value: Any = None, *, unset: bool = False) -> Room: ...
    def edit_many(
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
        stopped: bool = False,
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
        stopped: bool = False,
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

class KleiClient:
    def __init__(
        self,
        access_token: str | None = None,
        *,
        endpoints: KleiEndpoints | None = None,
        branch: str | None = None,
        regions: Sequence[Region] | None = None,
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
        region: Region,
        platform: Platform | None = None,
        *,
        timeout: float | None = None,
    ) -> Awaitable[dict[str, Any]]: ...
    def get_room(
        self, row_id: str, region: Region, *, timeout: float | None = None
    ) -> Awaitable[dict[str, Any] | None]: ...
    def get_lobbies(
        self,
        *,
        regions: Sequence[Region] | None = None,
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
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> Awaitable[dict[str, Any]]: ...
    def search_lobbies(
        self,
        *,
        filter: LobbyFilter | None = None,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> Awaitable[dict[str, Any]]: ...
    def search_rooms(
        self,
        *,
        filter: RoomFilter | None = None,
        regions: Sequence[Region] | None = None,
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
def event_capture(name: str) -> tuple[_Profile, list[str]]: ...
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
    def config(self) -> Configuration: ...
    def has_worlds(self) -> bool: ...
    def get_session(self, shard: str) -> str | None: ...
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

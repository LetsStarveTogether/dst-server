import builtins
from collections.abc import Awaitable, Iterable, Mapping, Sequence
from os import PathLike
from pathlib import Path
from typing import Any, Literal, SupportsIndex

from .events import GameEvent, SubscriptionBatch
from .external import (
    KleiEndpoints,
    Lobby,
    LobbyFilter,
    LobbyQuery,
    LobbySearch,
    Platform,
    QueryResult,
    Region,
    RoomDiscovery,
    RoomFilter,
    RoomProgress,
    RoomQuery,
    RoomSearch,
    Version,
    VersionSummary,
)
from .external import Room as KleiRoom
from .history import _NativeFilter, _NativeObservation, _NativePage, _Profile
from .live_history import _NativeBatch
from .management import HostRequest, HostStatus, RoomDefinition, RoomOutcome
from .maps import (
    GeneratedRoom,
    GeneratedVanillaRoom,
    GeneratedVanillaShard,
    GridLayer,
    ImageOrigin,
    MapEntity,
    MapFields,
    MapOrigin,
    MapRoad,
    TerrainStage,
)
from .settings import RoomInfo

class DstError(Exception):
    code: str
    details: Any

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
    ) -> Awaitable[Any]: ...
    def describe(self) -> Awaitable[dict[str, Any]]: ...
    def subscribe(
        self, kind: Literal["logs", "lifecycle", "events"]
    ) -> Awaitable[Subscription]: ...
    def close(self) -> Awaitable[None]: ...

class Subscription:
    def next(self, max_items: int = 512) -> Awaitable[SubscriptionBatch]: ...
    def next_history(
        self, max_items: int, filter: Mapping[str, object]
    ) -> Awaitable[_NativeBatch]: ...
    def close(self) -> Awaitable[None]: ...

def describe(scope: Literal["room", "shard"] = "room") -> list[dict[str, Any]]: ...
def inspect(directory: str | PathLike[str]) -> dict[str, Any]: ...
def run_cli(arguments: list[str]) -> int: ...

class _OperationSnapshot: ...

def _snapshot(value: HostRequest, remote: bool) -> _OperationSnapshot: ...

class MapView:
    @property
    def width(self) -> int: ...
    @property
    def height(self) -> int: ...
    @property
    def origin(self) -> MapOrigin: ...
    @property
    def tile_names(self) -> dict[int, str]: ...
    @property
    def tiles(self) -> bytes: ...
    @property
    def roads(self) -> dict[int, MapRoad] | None: ...
    @property
    def topology(self) -> Any: ...
    @property
    def adjacency(self) -> Any: ...
    def grid(self, name: GridLayer) -> bytes | None: ...
    def entities(self, prefab: str) -> list[MapEntity] | None: ...
    def to_cbor(self) -> Awaitable[bytes]: ...
    @staticmethod
    def from_cbor(data: bytes) -> Awaitable[MapView]: ...
    def to_json(self) -> Awaitable[bytes]: ...
    def render(
        self,
        format: Literal["svg", "png", "jpeg", "jpg"],
        *,
        options: Mapping[str, Any] | bytes | None = None,
    ) -> Awaitable[bytes]: ...
    def compare(
        self, other: MapView, *, fields: MapFields | None = None
    ) -> Awaitable[dict[str, Any]]: ...
    def compare_terrain_region(
        self, other: MapView, region: Mapping[str, Sequence[int]]
    ) -> Awaitable[dict[str, Any]]: ...

class NativeJob:
    def __init__(
        self,
        source: str | PathLike[str],
        install: str | PathLike[str],
        *,
        seeds: Mapping[str, SupportsIndex] | None = None,
        stage: Literal["after_startup", "at_generation"] = "after_startup",
        timeout: float = 900,
        snapshots: str | PathLike[str] | None = None,
        playable: str | PathLike[str] | None = None,
    ) -> None: ...

class GenerationBatch[T]:
    def next(self) -> Awaitable[tuple[int, T | Exception] | None]: ...
    def acknowledge(self) -> None: ...
    def close(self) -> Awaitable[None]: ...

def native_batch(
    source: Iterable[NativeJob], *, jobs: int = 1, fields: MapFields | None = None
) -> GenerationBatch[GeneratedRoom]: ...
def story_batch(
    seeds: Iterable[SupportsIndex], *, jobs: int = 1
) -> GenerationBatch[dict[str, Any]]: ...
def terrain_batch(
    seeds: Iterable[SupportsIndex],
    *,
    jobs: int = 1,
    stage: TerrainStage = "connected",
    fields: MapFields | None = None,
) -> GenerationBatch[MapView]: ...
def read_image_origin(
    source: str | PathLike[str] | bytes,
) -> Awaitable[ImageOrigin]: ...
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
    timeout: float = 120,
    snapshots: str | PathLike[str] | None = None,
) -> Awaitable[dict[str, MapView]]: ...
def start_export(
    room: str | PathLike[str],
    selected: Sequence[Mapping[str, Any]],
    destination: str | PathLike[str],
) -> GenerationBatch[None]: ...
def compare_generated(
    left: str | PathLike[str] | bytes, right: str | PathLike[str] | bytes
) -> Awaitable[dict[str, list[str]]]: ...
def choose_tasks(
    seed: SupportsIndex,
    *,
    task_set: Literal["default", "classic", "cave_default"] = "default",
    starting_variety: Literal["default", "classic", "highly random"] = "default",
) -> dict[str, Any]: ...
def surface_story(seed: SupportsIndex) -> Awaitable[dict[str, Any]]: ...
def start_surface(
    seed: SupportsIndex,
    *,
    source: PathLike[str] | str | None = None,
    session: str | None = None,
    snapshots: PathLike[str] | str | None = None,
    playable: PathLike[str] | str | None = None,
    fields: MapFields | None = None,
) -> GenerationBatch[GeneratedVanillaShard]: ...
def surface_world_batch(
    seeds: Iterable[SupportsIndex],
    *,
    jobs: int = 1,
    source: PathLike[str] | str | None = None,
    fields: MapFields | None = None,
) -> GenerationBatch[GeneratedVanillaShard]: ...
def start_vanilla(
    source: PathLike[str] | str,
    *,
    seeds: Mapping[str, SupportsIndex] | None = None,
    snapshots: PathLike[str] | str | None = None,
    playable: PathLike[str] | str | None = None,
    fields: MapFields | None = None,
) -> GenerationBatch[GeneratedVanillaRoom]: ...
def vanilla_room_batch(
    source: PathLike[str] | str,
    seeds: Iterable[Mapping[str, SupportsIndex]],
    *,
    jobs: int = 1,
    fields: MapFields | None = None,
) -> GenerationBatch[GeneratedVanillaRoom]: ...
def cave_story(seed: SupportsIndex) -> Awaitable[dict[str, Any]]: ...
def surface_roads(seed: SupportsIndex) -> GenerationBatch[dict[str, Any]]: ...
def surface_sites(seed: SupportsIndex) -> GenerationBatch[dict[str, Any]]: ...
def terrain(
    seed: SupportsIndex,
    *,
    cave: bool,
    stage: TerrainStage = "connected",
    fields: MapFields | None = None,
) -> GenerationBatch[MapView]: ...
def choose_layouts(
    seed: SupportsIndex,
    *,
    task_set: Literal["default", "classic", "cave_default"] = "default",
    starting_variety: Literal["default", "classic", "highly random"] = "default",
) -> dict[str, Any]: ...

class Configuration:
    def __init__(
        self, model: str, values: Mapping[str, Any] | None = None, **fields: Any
    ) -> None: ...
    @property
    def model(self) -> str: ...
    def dump(
        self, *, defaults: bool = False, secrets: bool = False
    ) -> dict[str, Any]: ...
    def replace(self, **changes: Any) -> Configuration: ...
    @staticmethod
    def parse(model: str, source: str, *, kind: str | None = None) -> Configuration: ...
    @staticmethod
    def load(
        directory: str | PathLike[str],
        *,
        world_kinds: dict[str, str] | None = None,
        level_kinds: dict[str, str] | None = None,
    ) -> Configuration: ...
    def render(self, *, multi_shard: bool = False) -> str: ...
    def files(self) -> dict[str, str]: ...
    def save(
        self, directory: str | PathLike[str], *, replace_permissions: bool = False
    ) -> list[Path]: ...
    @staticmethod
    def compose(parts: Sequence[Configuration]) -> Configuration: ...
    def build(
        self,
        *,
        token: str = "",
        cluster_key: str | None = None,
        settings: Configuration | Mapping[str, Any] | None = None,
    ) -> Configuration: ...

MAX_ROOM_SLOT: int

class Room:
    def __init__(
        self, value: Mapping[str, Any] | None = None, **fields: Any
    ) -> None: ...
    @property
    def number(self) -> int: ...
    @property
    def cluster(self) -> Configuration: ...
    def public_info(self, address: str | None = None) -> RoomInfo: ...
    def dump(
        self, *, defaults: bool = False, secrets: bool = False
    ) -> dict[str, Any]: ...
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
    def path(self, room_number: int) -> Path: ...
    def numbers(self) -> builtins.list[int]: ...
    def load(self, room_number: int) -> Room: ...
    def list(self) -> builtins.list[Room]: ...
    def save(self, room: Room) -> builtins.list[Path]: ...
    def save_policy(self, room: Room) -> None: ...

class Catalog:
    def __init__(self, value: Mapping[str, Any] | None = None) -> None: ...
    @staticmethod
    def lst() -> Catalog: ...
    def template_names(self) -> list[str]: ...
    def preset_names(self) -> list[str]: ...
    def preset(self, name: str) -> Configuration: ...
    def room_numbers(self) -> list[int]: ...
    def build_template(
        self,
        name: str,
        *,
        number: int | None = None,
        token: str = "",
        cluster_key: str | None = None,
        settings: Configuration | Mapping[str, Any] | None = None,
    ) -> Configuration: ...
    def fleet_room(
        self, room_number: int, *, token: str = "", cluster_key: str | None = None
    ) -> Room: ...
    def room_name(self, room_number: int) -> str: ...
    def room_schedule(self, room_number: int) -> dict[str, str] | None: ...

def template_names() -> list[str]: ...
def preset_names() -> list[str]: ...
def preset(name: str) -> Configuration: ...
def room_numbers() -> list[int]: ...
def build_template(
    name: str,
    *,
    number: int | None = None,
    token: str = "",
    cluster_key: str | None = None,
    settings: Configuration | Mapping[str, Any] | None = None,
) -> Configuration: ...
def fleet_room(
    room_number: int, *, token: str = "", cluster_key: str | None = None
) -> Room: ...
def room_name(room_number: int) -> str: ...
def room_schedule(room_number: int) -> tuple[str, int, int] | None: ...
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
        timeout: float = 1300.0,
    ) -> None: ...
    @property
    def node(self) -> str: ...
    def list(self) -> Awaitable[builtins.list[RoomOutcome[HostStatus]]]: ...
    def operate(
        self, number: int, request: HostRequest | _OperationSnapshot
    ) -> Awaitable[Any]: ...
    def deploy(self, number: int) -> Awaitable[RoomInfo]: ...
    def history_page(self, request: Mapping[str, object]) -> Awaitable[_NativePage]: ...
    def export(
        self,
        number: int,
        *,
        stopped: bool = False,
        client_compatible: bool = False,
        compression_level: int = 9,
    ) -> Awaitable[ClusterArchive]: ...

class Host:
    def __init__(
        self,
        root: str | PathLike[str],
        quadlet_dir: str | PathLike[str],
        *,
        systemctl: str | PathLike[str] | None = None,
        journalctl: str | PathLike[str] | None = None,
        user: bool = False,
        command_timeout: float = 30.0,
        port_start: int = 30000,
        port_end: int = 65535,
    ) -> None: ...
    @property
    def user(self) -> bool: ...
    @property
    def rooms(self) -> RoomStore: ...
    def is_managed(self, number: int) -> bool: ...
    def units(self, number: int) -> builtins.list[str]: ...
    def list(self) -> Awaitable[builtins.list[RoomOutcome[HostStatus]]]: ...
    def load(self, number: int) -> Awaitable[Room]: ...
    def export(
        self,
        number: int,
        *,
        stopped: bool = False,
        client_compatible: bool = False,
        compression_level: int = 9,
    ) -> Awaitable[ClusterArchive]: ...
    def create(self, definition: Room) -> Awaitable[Room]: ...
    def edit(self, definition: Room) -> Awaitable[Room]: ...
    def edit_fields(
        self,
        number: int,
        changes: Sequence[tuple[str, object]],
        unset: Sequence[str],
    ) -> Awaitable[Room]: ...
    def operate(
        self, number: int, request: HostRequest | _OperationSnapshot
    ) -> Awaitable[Any]: ...
    def batch(
        self, numbers: Sequence[int], request: HostRequest | _OperationSnapshot
    ) -> Awaitable[builtins.list[RoomOutcome[Any]]]: ...
    def provision(
        self, definitions: Sequence[Room]
    ) -> Awaitable[builtins.list[RoomOutcome[RoomDefinition]]]: ...
    def connect(self, number: int) -> Awaitable[Client]: ...
    def history_page(self, request: Mapping[str, object]) -> Awaitable[_NativePage]: ...
    def journal(
        self, numbers: Sequence[int], request: Mapping[str, Any]
    ) -> Awaitable[dict[str, Any]]: ...
    def follow_journal(
        self, numbers: Sequence[int], request: Mapping[str, Any]
    ) -> Awaitable[JournalStream]: ...

def parse_room_data(source: str) -> dict[str, object]: ...
def parse_room_progress(
    data: str | None, season: str | None = None
) -> RoomProgress: ...

class KleiClient:
    def __init__(
        self,
        access_token: str | None = None,
        *,
        endpoints: KleiEndpoints | None = None,
        request_timeout: float = 30.0,
        connect_timeout: float = 10.0,
        max_response_bytes: int = 33_554_432,
        lobby_concurrency: int = 8,
        room_concurrency: int = 24,
    ) -> None: ...
    def get_latest_build(self, version_type: str = "release") -> Awaitable[int]: ...
    def get_versions(self) -> Awaitable[list[Version]]: ...
    def get_version_summary(
        self, branch: str = "release"
    ) -> Awaitable[VersionSummary]: ...
    def get_regions(self) -> Awaitable[list[str]]: ...
    def lobby(
        self, region: Region, platform: Platform = "Steam"
    ) -> Awaitable[list[Lobby]]: ...
    def room(self, row_id: str, region: Region) -> Awaitable[KleiRoom | None]: ...
    def get_lobbies(
        self,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
    ) -> Awaitable[list[QueryResult[LobbyQuery, list[Lobby]]]]: ...
    def get_rooms(
        self, rooms: list[RoomQuery]
    ) -> Awaitable[list[QueryResult[RoomQuery, KleiRoom | None]]]: ...
    def discover_rooms(self) -> Awaitable[RoomDiscovery]: ...
    def search_lobbies(
        self,
        where: LobbyFilter | None = None,
        *,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
    ) -> Awaitable[LobbySearch]: ...
    def search_rooms(
        self,
        where: RoomFilter | None = None,
        *,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
    ) -> Awaitable[RoomSearch]: ...

class LogProcessError(RuntimeError):
    command: list[str]
    returncode: int
    diagnostics: str
    diagnostics_truncated: bool

class JournalCursorError(RuntimeError):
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
        completion_timeout: float,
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
        max_concurrency: int,
        max_record_bytes: int,
        max_output_bytes: int,
    ) -> None: ...
    def search(
        self, request: Mapping[str, Any], completion_timeout: float
    ) -> Awaitable[dict[str, Any]]: ...
    def query(
        self, request: Mapping[str, Any], completion_timeout: float
    ) -> Awaitable[dict[str, Any]]: ...

def event_capture(name: str) -> tuple[_Profile, list[str]]: ...
def event_names() -> list[str]: ...
def validate_event(value: object) -> GameEvent: ...
def validate_coverage(value: object) -> None: ...
def normalize_event_filter(value: Mapping[str, object]) -> _NativeFilter: ...
def decode_room_message(
    message: object, unit: str, user: bool, uid: str | None
) -> _NativeObservation | None: ...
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
    compression_level: int = 9,
) -> Awaitable[ClusterArchive]: ...

class ImportedCluster:
    @property
    def configuration(self) -> Configuration: ...
    @property
    def files(self) -> list[str]: ...
    def read_file(self, path: str | PathLike[str]) -> bytes: ...
    def save(self, destination: str | PathLike[str]) -> Awaitable[None]: ...
    def apply(
        self,
        destination: str | PathLike[str],
        *,
        level: Literal["data", "runtime", "all"] = "runtime",
    ) -> Awaitable[Configuration]: ...

def import_archive(
    source: str | PathLike[str] | ClusterArchive,
) -> Awaitable[ImportedCluster]: ...

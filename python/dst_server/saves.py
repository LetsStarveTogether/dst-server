# ruff: file-ignore[private-member-access]
"""Read, inspect, and query Don't Starve Together saves natively offline."""

from dataclasses import dataclass
from typing import Any, Literal, Self, TypedDict, Unpack
lazy from collections.abc import Mapping, Sequence
lazy from os import PathLike

from ._records import Record, decode, error
lazy from . import _native, maps
lazy from ._native import Save as _NativeSave
lazy from .config import ClusterConfig

type Path = str | PathLike[str]
type KleiEncoding = Literal["plain", "klei_1", "klei_1d"]
type PlayerSnapshotState = Literal["active", "despawned"]


@dataclass(frozen=True, slots=True)
class SnapshotRef(Record):
    shard: str
    session: str
    snapshot_id: int


@dataclass(frozen=True, slots=True)
class DecodedKlei:
    encoding: KleiEncoding
    payload: bytes


@dataclass(frozen=True, slots=True)
class WorldClock(Record):
    cycles: int
    day: int
    phase: str | None = None
    remaining_in_phase: float | None = None
    total_in_phase: float | None = None
    moon_phase_cycle: int | None = None


@dataclass(frozen=True, slots=True)
class WorldSeason(Record):
    season: str | None = None
    elapsed_days: int | None = None
    remaining_days: int | None = None
    total_days: int | None = None
    mode: str | None = None


@dataclass(frozen=True, slots=True)
class WorldSummary(Record):
    encoding: KleiEncoding
    shard: str | None
    session: str | None
    snapshot_id: int | None
    prefab: str | None
    build_version: str | None
    save_version: float | None
    seed: Any
    width: int | None
    height: int | None
    clock: WorldClock | None
    season: WorldSeason | None
    entity_total: int
    prefab_counts: dict[str, int]
    mods: list[str]
    byte_size: int


@dataclass(frozen=True, slots=True)
class PlayerData(Record):
    state: PlayerSnapshotState
    character: str | None
    position: tuple[float, float, float] | None
    age_days: float | None
    health: float | None
    hunger: float | None
    sanity: float | None
    is_ghost: bool | None
    has_map_explorer: bool
    data: Any = None


@dataclass(frozen=True, slots=True, kw_only=True)
class PlayerSummary(PlayerData):
    userid: str
    directory: str
    shard: str
    session: str
    latest_snapshot_id: int
    snapshot_count: int


class EntityFilter(TypedDict, total=False, closed=True):
    prefabs: list[str] | tuple[str, ...] | None
    prefix: str | None
    limit: int | None
    include_data: bool


@dataclass(frozen=True, slots=True)
class SavedEntity(Record):
    prefab: str
    id: int | None
    x: float | None
    y: float | None
    z: float | None
    data: Any = None


@dataclass(frozen=True, slots=True)
class EntityQueryResult(Record):
    total_matched: int
    truncated: bool
    counts_by_prefab: dict[str, int]
    entities: list[SavedEntity]


@dataclass(frozen=True, slots=True)
class ShardSummary(Record):
    shard: str
    session: str | None
    latest_snapshot_id: int | None
    snapshot_count: int
    player_count: int
    world: WorldSummary | None


@dataclass(frozen=True, slots=True)
class SaveInspection(Record):
    root: str | None
    shards: dict[str, ShardSummary]


class Save:
    """A directory handle or an in-memory collection of native files."""

    __slots__ = ("_native",)

    def __init__(self, source: _NativeSave) -> None:
        self._native = source

    @classmethod
    async def open(cls, source: Path) -> Self:
        """Open one dedicated room or client slot without reading its snapshots."""
        return cls(await _NativeSave.open(source))

    @classmethod
    def from_files(cls, files: Mapping[str, bytes]) -> Self:
        """Open unpacked files keyed by their paths relative to the save root."""
        return cls(_NativeSave.from_files(dict(files)))

    @property
    def shards(self) -> list[str]:
        return self._native.shards

    def config(self) -> ClusterConfig:
        return ClusterConfig._from_native(self._native.config())

    def has_worlds(self) -> bool:
        return self._native.has_worlds()

    def active_session(self, shard: str) -> str | None:
        return self._native.active_session(shard)

    def list_snapshots(self, shard: str) -> list[SnapshotRef]:
        """List numbered world files newest first. The head may still be in progress."""
        return [SnapshotRef(**item) for item in self._native.list_snapshots(shard)]

    async def read_map(
        self,
        shard: str,
        *,
        snapshot: int | None = None,
        fields: maps.MapFields | None = None,
    ) -> maps.MapView:
        """Read the latest complete map, or require the exact requested number."""
        return maps.MapView(
            await self._native.read_map(shard, snapshot=snapshot, fields=fields)
        )

    async def read_snapshot(
        self, selected: SnapshotRef, *, fields: maps.MapFields | None = None
    ) -> maps.MapView:
        return maps.MapView(
            await self._native.read_snapshot(selected.to_dict(), fields=fields)
        )

    async def export_snapshots(
        self, selected: Sequence[SnapshotRef], destination: Path
    ) -> None:
        """Publish exact worlds and metadata. Cancellation waits for staging cleanup."""
        await maps._single(
            _native.start_export(
                self._native, [item.to_dict() for item in selected], destination
            )
        )

    async def inspect(self) -> SaveInspection:
        return SaveInspection.from_dict(await self._native.inspect())

    async def inspect_world(
        self, shard: str, *, snapshot: int | None = None
    ) -> WorldSummary:
        return WorldSummary.from_dict(
            await self._native.inspect_world(shard, snapshot=snapshot)
        )

    async def list_players(
        self, shard: str | None = None, *, include_raw: bool = False
    ) -> list[PlayerSummary]:
        """Read the latest player snapshots on one shard or all shards."""
        return decode(
            list[PlayerSummary],
            await self._native.list_players(shard, include_raw=include_raw),
        )

    async def query_entities(
        self,
        shard: str,
        *,
        snapshot: int | None = None,
        **filters: Unpack[EntityFilter],
    ) -> EntityQueryResult:
        return EntityQueryResult.from_dict(
            await self._native.query_entities(shard, snapshot=snapshot, **filters)
        )


async def export_snapshots(
    source: Path | Save, selected: Sequence[SnapshotRef], destination: Path
) -> None:
    save = source if isinstance(source, Save) else await Save.open(source)
    await save.export_snapshots(selected, destination)


async def decode_klei(data: bytes) -> DecodedKlei:
    encoding, payload = await _native.decode_klei(data)
    return DecodedKlei(encoding=encoding, payload=payload)


async def encode_klei(payload: bytes, *, encoding: KleiEncoding = "klei_1d") -> bytes:
    return await _native.encode_klei(payload, encoding=encoding)


async def parse_world(data: bytes) -> WorldSummary:
    return WorldSummary.from_dict(await _native.parse_world(data))


async def parse_world_entities(
    data: bytes, **filters: Unpack[EntityFilter]
) -> EntityQueryResult:
    return EntityQueryResult.from_dict(
        await _native.parse_world_entities(data, **filters)
    )


async def parse_player(data: bytes, *, include_raw: bool = False) -> PlayerData:
    return PlayerData.from_dict(
        await _native.parse_player(data, include_raw=include_raw)
    )


async def inspect(source: Path | Save) -> SaveInspection:
    if isinstance(source, Save):
        return await source.inspect()
    return SaveInspection.from_dict(await _native.inspect_save(source))


def _require_shard(shard: str | None) -> str:
    if shard is None:
        message = "reading a save requires a shard"
        raise error(code="invalid", message=message, details={"field": "shard"})
    return shard


async def inspect_world(
    source: Path | Save,
    *,
    shard: str | None = None,
    snapshot: int | None = None,
) -> WorldSummary:
    if isinstance(source, Save):
        return await source.inspect_world(_require_shard(shard), snapshot=snapshot)
    return WorldSummary.from_dict(
        await _native.inspect_world(source, shard=shard, snapshot=snapshot)
    )


async def list_players(
    source: Path | Save,
    *,
    shard: str | None = None,
    include_raw: bool = False,
) -> list[PlayerSummary]:
    if isinstance(source, Save):
        return await source.list_players(shard, include_raw=include_raw)
    return decode(
        list[PlayerSummary],
        await _native.list_players(source, shard=shard, include_raw=include_raw),
    )


async def query_entities(
    source: Path | Save,
    *,
    shard: str | None = None,
    snapshot: int | None = None,
    **filters: Unpack[EntityFilter],
) -> EntityQueryResult:
    if isinstance(source, Save):
        return await source.query_entities(
            _require_shard(shard), snapshot=snapshot, **filters
        )
    return EntityQueryResult.from_dict(
        await _native.query_entities(source, shard=shard, snapshot=snapshot, **filters)
    )


__all__ = [
    "DecodedKlei",
    "EntityFilter",
    "EntityQueryResult",
    "KleiEncoding",
    "PlayerData",
    "PlayerSnapshotState",
    "PlayerSummary",
    "Save",
    "SaveInspection",
    "SavedEntity",
    "ShardSummary",
    "SnapshotRef",
    "WorldClock",
    "WorldSeason",
    "WorldSummary",
    "decode_klei",
    "encode_klei",
    "export_snapshots",
    "inspect",
    "inspect_world",
    "list_players",
    "parse_player",
    "parse_world",
    "parse_world_entities",
    "query_entities",
]

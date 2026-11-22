# ruff: file-ignore[async-function-with-timeout]
"""Klei reads performed by the native SDK, exposed as asyncio coroutines."""

from dataclasses import dataclass, fields
from typing import Any, Literal, Self, TypedDict
lazy from collections.abc import Mapping, Sequence

from ._records import Failure, Outcome, Record, decode
lazy from ._native import KleiClient as _KleiClient
lazy from ._native import parse_room_data
lazy from ._native import parse_room_progress as _parse_room_progress

__all__ = [
    "KleiClient",
    "KleiEndpoints",
    "Lobby",
    "LobbyFilter",
    "LobbyQuery",
    "LobbyRows",
    "LobbySearch",
    "Platform",
    "Player",
    "QueryFailure",
    "QueryResult",
    "Region",
    "Room",
    "RoomDiscovery",
    "RoomFilter",
    "RoomProgress",
    "RoomQuery",
    "RoomSearch",
    "SearchSummary",
    "Secondary",
    "Version",
    "VersionAnnouncements",
    "VersionSummary",
    "parse_room_data",
    "parse_room_progress",
]

type Region = Literal["us-east-1", "eu-central-1", "ap-southeast-1", "ap-east-1"]
type Platform = Literal["Steam", "PSN", "Rail", "XBone", "Switch"]


class KleiEndpoints(TypedDict, total=False, closed=True):
    """Explicit trusted endpoint overrides; room endpoints receive the token."""

    builds: str
    versions: str
    regions: str
    lobby: str
    room: str


@dataclass(frozen=True, slots=True)
class Version(Record):
    number: int
    type: Literal["Release", "Test"]
    date: str
    url: str
    row_id: int | None
    release_id: int | None
    is_current_release: bool
    is_hotfix: bool


@dataclass(frozen=True, slots=True)
class VersionAnnouncements(Record):
    max_release: int | None
    max_test: int | None
    marked_current: list[Version]


@dataclass(frozen=True, slots=True)
class VersionSummary(Record):
    branch: str
    build: Outcome[int]
    announcements: Outcome[VersionAnnouncements]


_WIRE_NAMES = {"row_id": "__rowId", "addr": "__addr"}


@dataclass(frozen=True, slots=True)
class _Row(Record):
    extra: dict[str, object]

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> Self:
        # Native lobby and secondary rows always include __addr, even when null.
        if "__addr" in data:
            data = _wire_fields(cls, data)
        return super().from_dict(data)


def _wire_fields(cls: type[_Row], data: Mapping[str, Any]) -> dict[str, Any]:
    # Separate extensions before translating names so they cannot overwrite IDs.
    extra = dict(data)
    known = {
        item.name: extra.pop(_WIRE_NAMES.get(item.name, item.name))
        for item in fields(cls)
        if item.name != "extra"
    }
    if "players" in known:
        known["players"] = [_wire_fields(Player, row) for row in known["players"]]
    return {**known, "extra": extra}


@dataclass(frozen=True, slots=True)
class Player(_Row):
    name: str
    netid: str
    prefab: str
    colour: str
    eventlevel: int


@dataclass(frozen=True, slots=True)
class Secondary(_Row):
    id: str
    port: int | None
    addr: str | None
    steamid: str | None


@dataclass(frozen=True, slots=True)
class Lobby(_Row):
    row_id: str
    name: str
    addr: str
    port: int
    host: str
    connected: int
    maxconnections: int
    v: int
    allownewplayers: bool
    clanonly: bool
    clienthosted: bool
    dedicated: bool
    fo: bool
    lanonly: bool
    mods: bool
    password: bool
    pvp: bool
    serverpaused: bool
    platform: int
    session: str
    guid: str
    intent: str
    steamroom: str
    region: Region
    tags: str | None
    mode: str | None
    season: str | None
    steamclanid: str | None
    ownernetid: str | None
    steamid: str | None
    secondaries: dict[str, Secondary] | None


@dataclass(frozen=True, slots=True)
class LobbyRows(Record):
    """Valid lobby rows and the number of invalid rows dropped from the response."""

    rows: list[Lobby]
    invalid: int


@dataclass(frozen=True, slots=True)
class Room(Lobby):
    tick: int
    clientmodsoff: bool
    nat: int
    data: str | None
    worldgen: str | None
    mods_info: list[object] | None
    players: list[Player]
    desc: str | None


@dataclass(frozen=True, slots=True)
class RoomProgress(Record):
    status: Literal["missing", "parsed", "invalid"]
    season: str | None
    day: int | None
    dayselapsedinseason: int | None
    daysleftinseason: int | None
    constant_season: bool | None


def parse_room_progress(data: str | None, season: str | None = None) -> RoomProgress:
    return RoomProgress.from_dict(_parse_room_progress(data, season))


@dataclass(frozen=True, slots=True)
class LobbyQuery(Record):
    region: Region
    platform: Platform


@dataclass(frozen=True, slots=True)
class RoomQuery(Record):
    row_id: str
    region: Region


@dataclass(frozen=True, slots=True)
class QueryResult[Q, T](Record):
    query: Q
    result: Outcome[T]


@dataclass(frozen=True, slots=True)
class RoomDiscovery(Record):
    lobbies: list[QueryResult[LobbyQuery, LobbyRows]]
    rooms: list[QueryResult[RoomQuery, Room | None]]


class LobbyFilter(TypedDict, total=False, closed=True):
    """Match all supplied conditions, including every requested tag.

    Name substrings ignore case. Numeric bounds are inclusive.
    """

    host: str
    name_contains: str
    tags: list[str] | tuple[str, ...]
    min_players: int
    max_players: int
    min_free_slots: int
    password: bool
    paused: bool
    dedicated: bool
    clan_only: bool
    client_hosted: bool
    lan_only: bool
    mods: bool
    pvp: bool
    season: str
    build: int
    mode: str
    intent: str
    allow_new_players: bool


class RoomFilter(TypedDict, total=False, closed=True):
    """One player must satisfy every specified player condition."""

    lobby: LobbyFilter
    min_day: int
    max_day: int
    player_name_contains: str
    player_netid: str
    player_prefab: str


@dataclass(frozen=True, slots=True)
class SearchSummary(Record):
    """Counts cover unique matches. Active rooms have at least one player."""

    matched: int
    active: int
    players: int
    capacity: int
    invalid_lobbies: int
    incomplete: bool


@dataclass(frozen=True, slots=True)
class QueryFailure[Q](Record):
    query: Q
    error: Failure


@dataclass(frozen=True, slots=True)
class LobbySearch(Record):
    lobbies: list[Lobby]
    lobby_errors: list[QueryFailure[LobbyQuery]]
    summary: SearchSummary


@dataclass(frozen=True, slots=True)
class RoomSearch(Record):
    """Missing rooms vanished before lookup.

    Unknown days and incomplete player lists can prevent a conclusive match.
    """

    rooms: list[Room]
    lobby_errors: list[QueryFailure[LobbyQuery]]
    room_errors: list[QueryFailure[RoomQuery]]
    missing: list[RoomQuery]
    unknown_day: list[RoomQuery]
    unknown_players: list[RoomQuery]
    unmatched: list[RoomQuery]
    summary: SearchSummary


class KleiClient:
    """Bounded Klei requests with per-query results for batches.

    Omitted arguments inherit the client's defaults. The timeout applies to
    each HTTP request, including each room lookup. Cancellation stops pending
    requests. Additional upstream fields are available in each row's ``extra``.
    """

    __slots__ = ("_client",)

    def __init__(
        self,
        access_token: str | None = None,
        *,
        endpoints: KleiEndpoints | None = None,
        proxy: str | None = None,
        branch: str | None = None,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
        timeout: float | None = None,
        connect_timeout: float | None = None,
        max_response_bytes: int | None = None,
        lobby_concurrency: int | None = None,
        room_concurrency: int | None = None,
    ) -> None:
        self._client = _KleiClient(
            access_token,
            endpoints=endpoints,
            proxy=proxy,
            branch=branch,
            regions=regions,
            platforms=platforms,
            timeout=timeout,
            connect_timeout=connect_timeout,
            max_response_bytes=max_response_bytes,
            lobby_concurrency=lobby_concurrency,
            room_concurrency=room_concurrency,
        )

    async def get_latest_build(
        self, *, branch: str | None = None, timeout: float | None = None
    ) -> int:
        return await self._client.get_latest_build(branch=branch, timeout=timeout)

    async def get_versions(self, *, timeout: float | None = None) -> list[Version]:
        return decode(list[Version], await self._client.get_versions(timeout=timeout))

    async def get_version_summary(
        self, *, branch: str | None = None, timeout: float | None = None
    ) -> VersionSummary:
        """Report the branch build and forum announcements independently."""
        return VersionSummary.from_dict(
            await self._client.get_version_summary(branch=branch, timeout=timeout)
        )

    async def get_regions(self, *, timeout: float | None = None) -> list[str]:
        return await self._client.get_regions(timeout=timeout)

    async def get_lobby(
        self,
        region: Region,
        platform: Platform | None = None,
        *,
        timeout: float | None = None,
    ) -> LobbyRows:
        """Omit platform only when the client is configured for one platform."""
        return LobbyRows.from_dict(
            await self._client.get_lobby(region, platform, timeout=timeout)
        )

    async def get_room(
        self, row_id: str, region: Region, *, timeout: float | None = None
    ) -> Room | None:
        row = await self._client.get_room(row_id, region, timeout=timeout)
        return None if row is None else Room.from_dict(row)

    async def get_lobbies(
        self,
        *,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> list[QueryResult[LobbyQuery, LobbyRows]]:
        rows = await self._client.get_lobbies(
            regions=regions,
            platforms=platforms,
            concurrency=concurrency,
            timeout=timeout,
        )
        return decode(list[QueryResult[LobbyQuery, LobbyRows]], rows)

    async def get_rooms(
        self,
        rooms: Sequence[RoomQuery],
        *,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> list[QueryResult[RoomQuery, Room | None]]:
        rows = await self._client.get_rooms(
            [room.to_dict() if isinstance(room, RoomQuery) else room for room in rooms],
            concurrency=concurrency,
            timeout=timeout,
        )
        return decode(list[QueryResult[RoomQuery, Room | None]], rows)

    async def discover_rooms(
        self,
        *,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> RoomDiscovery:
        return RoomDiscovery.from_dict(
            await self._client.discover_rooms(
                regions=regions,
                platforms=platforms,
                concurrency=concurrency,
                timeout=timeout,
            )
        )

    async def search_lobbies(
        self,
        *,
        filter: LobbyFilter | None = None,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> LobbySearch:
        """Return unique matching lobbies and report failures by region and platform."""
        return LobbySearch.from_dict(
            await self._client.search_lobbies(
                filter=filter,
                regions=regions,
                platforms=platforms,
                concurrency=concurrency,
                timeout=timeout,
            )
        )

    async def search_rooms(
        self,
        *,
        filter: RoomFilter | None = None,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
        concurrency: int | None = None,
        timeout: float | None = None,
    ) -> RoomSearch:
        """Use the token to fetch candidate rooms and recheck every condition."""
        return RoomSearch.from_dict(
            await self._client.search_rooms(
                filter=filter,
                regions=regions,
                platforms=platforms,
                concurrency=concurrency,
                timeout=timeout,
            )
        )

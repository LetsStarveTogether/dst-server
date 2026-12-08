"""Klei reads performed by the native SDK, exposed as asyncio coroutines."""

from typing import Literal, ReadOnly, TypedDict
lazy from collections.abc import Sequence

lazy from ._native import KleiClient as _KleiClient
lazy from ._native import parse_room_data, parse_room_progress

__all__ = [
    "KleiClient",
    "KleiEndpoints",
    "Lobby",
    "LobbyFilter",
    "LobbyQuery",
    "LobbySearch",
    "Platform",
    "Player",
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


class _Error(TypedDict, closed=True):
    code: str
    message: str
    details: object


class _Success[T](TypedDict, closed=True):
    status: Literal["success"]
    value: T


class _Failure(TypedDict, closed=True):
    status: Literal["failure"]
    error: _Error


class Version(TypedDict, closed=True):
    number: int
    type: Literal["Release", "Test"]
    date: str
    url: str
    row_id: int | None
    release_id: int | None
    is_current_release: bool
    is_hotfix: bool


class VersionAnnouncements(TypedDict, closed=True):
    max_release: int | None
    max_test: int | None
    marked_current: list[Version]


class VersionSummary(TypedDict, closed=True):
    branch: str
    build: _Success[int] | _Failure
    announcements: _Success[VersionAnnouncements] | _Failure


class Player(TypedDict, extra_items=ReadOnly[object]):
    name: str
    netid: str
    prefab: str
    colour: str
    eventlevel: int


# Class syntax would mangle Klei's double-underscore keys.
Secondary = TypedDict(
    "Secondary",
    {"id": str, "port": int | None, "__addr": str | None, "steamid": str | None},
    extra_items=ReadOnly[object],
)

Lobby = TypedDict(
    "Lobby",
    {
        "__rowId": str,
        "name": str,
        "__addr": str,
        "port": int,
        "host": str,
        "connected": int,
        "maxconnections": int,
        "v": int,
        "allownewplayers": bool,
        "clanonly": bool,
        "clienthosted": bool,
        "dedicated": bool,
        "fo": bool,
        "lanonly": bool,
        "mods": bool,
        "password": bool,
        "pvp": bool,
        "serverpaused": bool,
        "platform": int,
        "session": str,
        "guid": str,
        "intent": str,
        "steamroom": str,
        "region": Region,
        "tags": str | None,
        "mode": str | None,
        "season": str | None,
        "steamclanid": str | None,
        "ownernetid": str | None,
        "steamid": str | None,
        "secondaries": dict[str, Secondary] | None,
    },
    extra_items=ReadOnly[object],
)


class Room(Lobby):
    tick: int
    clientmodsoff: bool
    nat: int
    data: str | None
    worldgen: str | None
    mods_info: list[object] | None
    players: list[Player]
    desc: str | None


class RoomProgress(TypedDict, closed=True):
    status: Literal["missing", "parsed", "invalid"]
    season: str | None
    day: int | None
    dayselapsedinseason: int | None
    daysleftinseason: int | None
    constant_season: bool | None


class LobbyQuery(TypedDict, closed=True):
    region: Region
    platform: Platform


class RoomQuery(TypedDict, closed=True):
    row_id: str
    region: Region


class QueryResult[Q, T](TypedDict, closed=True):
    query: Q
    result: _Success[T] | _Failure


class RoomDiscovery(TypedDict, closed=True):
    lobbies: list[QueryResult[LobbyQuery, list[Lobby]]]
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
    version: int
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


class SearchSummary(TypedDict, closed=True):
    """Counts cover unique matches. Active rooms have at least one player."""

    matched: int
    active: int
    players: int
    capacity: int
    invalid_lobbies: int
    incomplete: bool


class _QueryError[Q](TypedDict, closed=True):
    query: Q
    error: _Error


class LobbySearch(TypedDict, closed=True):
    lobbies: list[Lobby]
    lobby_errors: list[_QueryError[LobbyQuery]]
    summary: SearchSummary


class RoomSearch(TypedDict, closed=True):
    """Missing rooms vanished before lookup.

    Unknown days and incomplete player lists can prevent a conclusive match.
    """

    rooms: list[Room]
    lobby_errors: list[_QueryError[LobbyQuery]]
    room_errors: list[_QueryError[RoomQuery]]
    missing: list[RoomQuery]
    unknown_day: list[RoomQuery]
    unknown_players: list[RoomQuery]
    unmatched: list[RoomQuery]
    summary: SearchSummary


class KleiClient:
    """Bounded Klei requests with per-query results for batches.

    Lobby and room results retain upstream fields and decoded players.
    Batch results contain ``query`` and ``result`` objects, including failures.
    Cancelling a coroutine cancels its pending native HTTP requests.
    """

    __slots__ = ("_client",)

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
    ) -> None:
        self._client = _KleiClient(
            access_token,
            endpoints=endpoints,
            request_timeout=request_timeout,
            connect_timeout=connect_timeout,
            max_response_bytes=max_response_bytes,
            lobby_concurrency=lobby_concurrency,
            room_concurrency=room_concurrency,
        )

    async def get_latest_build(self, version_type: str = "release") -> int:
        return await self._client.get_latest_build(version_type)

    async def get_versions(self) -> list[Version]:
        return await self._client.get_versions()

    async def get_version_summary(self, branch: str = "release") -> VersionSummary:
        """Report the branch build and forum announcements independently."""
        return await self._client.get_version_summary(branch)

    async def get_regions(self) -> list[str]:
        return await self._client.get_regions()

    async def lobby(self, region: Region, platform: Platform = "Steam") -> list[Lobby]:
        return await self._client.lobby(region, platform)

    async def room(self, row_id: str, region: Region) -> Room | None:
        return await self._client.room(row_id, region)

    async def get_lobbies(
        self,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
    ) -> list[QueryResult[LobbyQuery, list[Lobby]]]:
        return await self._client.get_lobbies(regions, platforms)

    async def get_rooms(
        self, rooms: Sequence[RoomQuery]
    ) -> list[QueryResult[RoomQuery, Room | None]]:
        return await self._client.get_rooms(list(rooms))

    async def discover_rooms(self) -> RoomDiscovery:
        return await self._client.discover_rooms()

    async def search_lobbies(
        self,
        where: LobbyFilter | None = None,
        *,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
    ) -> LobbySearch:
        """Return unique matching lobbies and report failures by region and platform."""
        return await self._client.search_lobbies(
            where, regions=regions, platforms=platforms
        )

    async def search_rooms(
        self,
        where: RoomFilter | None = None,
        *,
        regions: Sequence[Region] | None = None,
        platforms: Sequence[Platform] | None = None,
    ) -> RoomSearch:
        """Use the token to fetch candidate rooms and recheck every condition."""
        return await self._client.search_rooms(
            where, regions=regions, platforms=platforms
        )

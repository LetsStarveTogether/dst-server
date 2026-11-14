"""Per-room player activity and deduplicated playtime across managed rooms."""

from collections.abc import Mapping
from dataclasses import dataclass
from datetime import datetime, timedelta
from typing import Any, Literal, Self, TypedDict

from ._records import Failure, Record, _utc
from .identity import RoomId

type ActivityKind = Literal[
    "play",
    "death",
    "revival",
    "craft",
    "pick",
    "harvest",
    "plant",
    "fish",
    "work",
    "dish",
    "deploy",
    "gap",
]


@dataclass(frozen=True, slots=True)
class PlayInterval(Record):
    character: str


@dataclass(frozen=True, slots=True)
class Death(Record):
    victim: str
    count: int
    is_player: bool
    is_epic: bool
    cause: str | None
    afflicter: str | None
    attribution: Literal["direct", "owner"] | None


@dataclass(frozen=True, slots=True)
class Revival(Record):
    method: Literal["ghost", "corpse", "charlie"]


@dataclass(frozen=True, slots=True)
class Production(Record):
    source: str | None
    recipe: str | None
    action: str | None
    count: int | None
    products: dict[str, int] | None


@dataclass(frozen=True, slots=True)
class Gap(Record):
    domain: Literal["all", "playtime", "gameplay"]
    reason: str


@dataclass(frozen=True, slots=True)
class Activity(Record):
    id: int
    kind: ActivityKind
    at: datetime
    until: datetime | None
    shard: str | None
    survivor_id: str | None
    related_survivor_id: str | None
    event_uid: str | None
    data: PlayInterval | Death | Revival | Production | Gap


@dataclass(frozen=True, slots=True)
class ActivityCursor(Record):
    database_id: str
    id: int


@dataclass(frozen=True, slots=True)
class ActivityPage(Record):
    items: list[Activity]
    next: ActivityCursor
    has_more: bool


class ActivityOptions(TypedDict, total=False, closed=True):
    survivor_id: str | None
    kinds: list[ActivityKind] | tuple[ActivityKind, ...]
    shards: list[str] | tuple[str, ...]
    since: datetime | None
    until: datetime | None
    after: ActivityCursor | None
    page_size: int


def _window(since: datetime | None, until: datetime | None) -> dict[str, str | None]:
    return {
        "since": _utc(since).isoformat() if since is not None else None,
        "until": _utc(until).isoformat() if until is not None else None,
    }


def _query(options: ActivityOptions) -> dict[str, object]:
    after = options.get("after")
    return {
        **options,
        **_window(options.get("since"), options.get("until")),
        "after": after.to_dict() if after is not None else None,
    }


@dataclass(frozen=True, slots=True)
class PlayerStats(Record):
    playtime: timedelta
    by_character: dict[str, timedelta]
    deaths: int
    kills: int
    indirect_kills: int
    epic_kills: int
    revivals: int
    rescues: int
    actions: dict[str, int]
    products: dict[str, int]
    incomplete_products: int


@dataclass(frozen=True, slots=True)
class RoomReport(Record):
    stats: PlayerStats
    by_shard: dict[str, timedelta]
    recording_since: datetime
    gaps: list[Activity]


@dataclass(frozen=True, slots=True)
class StatsFailure(Record):
    node: str
    number: int | None
    error: Failure


@dataclass(frozen=True, slots=True)
class PlayerReport(Record):
    survivor_id: str
    total: PlayerStats
    rooms: dict[RoomId, RoomReport]
    failures: list[StatsFailure]
    incomplete: bool

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> Self:
        rooms = {RoomId.from_dict(key): value for key, value in data["rooms"]}
        return super().from_dict({**data, "rooms": rooms})

    def to_dict(self) -> dict[str, Any]:
        data = super().to_dict()
        data["rooms"] = [[key.to_dict(), value] for key, value in data["rooms"].items()]
        return data

"""Room definitions, native presets and offline room storage."""

from collections.abc import Mapping
from dataclasses import dataclass, field
from typing import Any, Self

from ._records import Record, error
from .config import ClusterConfig, DailyWindow, DeploymentOptions, Policy
lazy from ._native import MAX_ROOM_SLOT, Catalog, Room, RoomStore

__all__ = [
    "MAX_ROOM_SLOT",
    "Catalog",
    "Room",
    "RoomInfo",
    "RoomSchedule",
    "RoomSpec",
    "RoomStore",
    "ShardInfo",
]


@dataclass(slots=True, kw_only=True)
class RoomSpec(Record):
    """Game and deployment settings independent of a room number."""

    cluster: ClusterConfig = field(default_factory=ClusterConfig)
    policy: Policy = field(default_factory=Policy)
    deployment: DeploymentOptions = field(default_factory=DeploymentOptions)
    template: str | None = None

    def __setattr__(self, name: str, value: object) -> None:
        # Raw mappings would bypass the nested models' credential masking.
        expected = RoomSpec.__annotations__.get(name)
        if expected is not None and not isinstance(value, expected):
            raise error(code="invalid", message=f"invalid RoomSpec.{name}")
        object.__setattr__(self, name, value)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> Self:
        if not isinstance(data, Mapping):
            raise error(code="invalid", message="RoomSpec requires a mapping")
        for key in data:
            if key not in cls.__annotations__:
                raise error(code="invalid", message=f"unknown RoomSpec field {key!r}")
        return super().from_dict(data)

    @classmethod
    def from_room(cls, room: Room) -> Self:
        return cls.from_dict(room._spec())  # ruff: ignore[private-member-access]

    def to_room(self, number: int) -> Room:
        """Create a validated snapshot for a numbered room."""
        return Room(
            number=number,
            template=self.template,
            cluster=self.cluster,
            policy=self.policy,
            deployment=self.deployment,
        )


@dataclass(frozen=True, slots=True)
class RoomSchedule(Record):
    label: str
    start: str
    end: str


@dataclass(frozen=True, slots=True)
class ShardInfo(Record):
    name: str | None
    is_master: bool
    world_kind: str | None
    settings_preset: str | None
    worldgen_preset: str | None
    game_port: int | None
    connect_code: str | None


@dataclass(frozen=True, slots=True)
class RoomInfo(Record):
    number: int
    name: str | None
    template: str | None
    game_mode: str
    max_players: int
    pvp: bool
    pause_when_empty: bool
    password_required: bool
    timezone: str
    schedule: list[DailyWindow]
    idle_regeneration: bool
    workshop_ids: list[int]
    shards: dict[str, ShardInfo]

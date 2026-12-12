"""Gameplay controls for a local Agent, with results keyed by shard directory."""

# Timeouts are enforced by the native Agent transport.
# ruff: file-ignore[async-function-with-timeout]

from dataclasses import dataclass
from typing import Any, TypedDict, overload
lazy from collections.abc import Mapping, Sequence
lazy from os import PathLike
lazy from typing import Literal, Self

from ._records import Outcome, Record, decode
lazy from ._cleanup import finish
lazy from ._native import Client as _Client
lazy from ._native import describe
lazy from ._operations import (
    Countdown,
    GameStatus,
    OutputStats,
    Permissions,
    SessionIdentity,
    ShardStatus,
)
lazy from .config import ClusterConfig, ClusterSettings, ConfigSource, Policy, _cluster
lazy from .events import Capability, Fault, Recording, Subscription, TelemetryStatus

__all__ = [
    "AgentClient",
    "ConfigChanges",
    "ConnectedShard",
    "Container",
    "Countdown",
    "Description",
    "Entity",
    "Evaluation",
    "ExitSummary",
    "GameStatus",
    "Health",
    "HealthError",
    "Inventory",
    "Item",
    "LuaError",
    "LuaValue",
    "Meter",
    "MethodDescription",
    "Mod",
    "Permissions",
    "Player",
    "PlayerAge",
    "PlayerDetails",
    "PlayerLocation",
    "PlayerState",
    "PlayerVitals",
    "Position",
    "Presence",
    "QueuedUpdate",
    "RestartResult",
    "Room",
    "Runtime",
    "SaveReceipt",
    "Scope",
    "SessionIdentity",
    "ShardExit",
    "ShardStatus",
    "Slot",
    "SnapshotList",
    "SnapshotRecord",
    "StopResult",
    "Subscription",
    "Vote",
    "VoteCommand",
    "VoteOption",
    "VoteStatus",
    "Voter",
    "World",
    "describe",
]

_DEFAULT = sentinel("_DEFAULT")

type Scope = Literal["room", "shard"]


class MethodDescription(TypedDict, closed=True):
    name: str
    mutation: bool
    scopes: list[Scope]
    default_timeout: float
    arguments_schema: dict[str, Any]


class Description(TypedDict, closed=True):
    room: list[MethodDescription]
    shard: list[MethodDescription]


@dataclass(frozen=True, slots=True)
class VoteCommand(Record):
    command: str
    command_hash: int
    requires_target: bool
    options: list[str]
    timeout: int
    minimum_pass_count: int
    minimum_starter_age: float | None


@dataclass(frozen=True, slots=True)
class VoteOption(Record):
    description: str
    count: int


@dataclass(frozen=True, slots=True)
class Voter(Record):
    userid: str
    can_vote: bool
    selection: int | None


@dataclass(frozen=True, slots=True)
class Vote(Record):
    command: str
    command_hash: int
    starter_userid: str | None
    target_userid: str | None
    countdown: int
    options: list[VoteOption]
    voters: list[Voter]


@dataclass(frozen=True, slots=True)
class VoteStatus(Record):
    enabled: bool
    current: Vote | None = None


@dataclass(frozen=True, slots=True)
class SnapshotRecord(Record):
    snapshot_id: int
    world_file: str | None
    metadata: dict[str, Any] | None


@dataclass(frozen=True, slots=True)
class SnapshotList(Record):
    session_id: str
    snapshots: list[SnapshotRecord]
    has_more: bool


@dataclass(frozen=True, slots=True)
class SaveReceipt(Record):
    snapshot_id: int
    sessions_by_shard: dict[str, str]


@dataclass(frozen=True, slots=True)
class ExitSummary(Record):
    returncode: int | None
    forced: bool
    output_drained: bool
    protocol_error: str | None
    stats: OutputStats


@dataclass(frozen=True, slots=True)
class ShardExit(Record):
    shard: str
    result: Outcome[ExitSummary]


@dataclass(frozen=True, slots=True)
class StopResult(Record):
    force_requested: bool
    shards: list[ShardExit]


type PlayerState = Literal["loading", "active", "departing", "disconnected", "conflict"]


@dataclass(frozen=True, slots=True)
class RestartResult(Record):
    stopped: StopResult
    restart: bool


@dataclass(frozen=True, slots=True)
class QueuedUpdate(Record):
    queued: bool
    restart: bool


@dataclass(frozen=True, slots=True)
class ConfigChanges(Record):
    changed: list[str]
    policy_changed: bool


@dataclass(frozen=True, slots=True)
class Health(Record):
    generation: int
    control_ready: bool
    recording: Recording
    telemetry_status: TelemetryStatus
    events_emitted: int
    errors: int
    play_queue_dropped: int
    revision: int
    capabilities: dict[str, Capability]
    faults: dict[str, Fault]
    last_error: HealthError | None = None


@dataclass(frozen=True, slots=True)
class HealthError(Record):
    stage: str
    message: Fault
    count: int
    revision: int


@dataclass(frozen=True, slots=True)
class Presence(Record):
    session_id: str
    observation_epoch: int
    reliable: bool
    client_count: int
    player_count: int
    idle_seconds: float
    observed_seconds: float
    max_players: int
    outdated_mods: list[str]
    day: int | None = None


@dataclass(frozen=True, slots=True)
class Runtime(Record):
    session_id: str
    snapshot: int
    shard_id: str
    is_master_shard: bool
    is_cave: bool
    build_version: str
    level_id: str
    branch: str
    app_version: str
    seeded_regeneration: bool
    seed: int | None = None
    save_version: float | None = None
    generated_on_save_version: float | None = None


@dataclass(frozen=True, slots=True)
class ConnectedShard(Record):
    id: str
    name: str
    is_current: bool
    ready: bool
    tags: list[str]


@dataclass(frozen=True, slots=True)
class Mod(Record):
    id: str
    name: str
    version: str


@dataclass(frozen=True, slots=True)
class Room(Record):
    name: str
    description: str
    game_mode: str
    max_players: int
    player_count: int
    pvp: bool
    is_paused: bool
    has_password: bool
    is_dedicated: bool
    is_online: bool
    lan_only: bool
    friends_only: bool
    mods_enabled: bool
    clan_only: bool
    shard_id: str
    is_master_shard: bool
    playstyle: str | None = None
    clan_id: str | None = None


@dataclass(frozen=True, slots=True)
class World(Record):
    age: float
    cycles: int
    day: int
    time: float
    is_day: bool
    is_dusk: bool
    is_night: bool
    is_waxing_moon: bool
    is_full_moon: bool
    is_new_moon: bool
    season: str
    is_cave: bool
    time_in_phase: float | None = None
    phase: str | None = None
    moon_phase: str | None = None
    is_spring: bool | None = None
    is_summer: bool | None = None
    is_autumn: bool | None = None
    is_winter: bool | None = None
    elapsed_days_in_season: float | None = None
    season_progress: float | None = None
    remaining_days_in_season: float | None = None
    spring_length: float | None = None
    summer_length: float | None = None
    autumn_length: float | None = None
    winter_length: float | None = None
    temperature: float | None = None
    moisture: float | None = None
    moisture_ceiling: float | None = None
    precipitation_probability: float | None = None
    precipitation_rate: float | None = None
    precipitation: str | None = None
    is_raining: bool | None = None
    is_snowing: bool | None = None
    is_lunar_hailing: bool | None = None
    is_acid_raining: bool | None = None
    is_snow_covered: bool | None = None
    snow_level: float | None = None
    lunar_hail_level: float | None = None
    lunar_hail_rate: float | None = None
    wetness: float | None = None
    is_wet: bool | None = None


@dataclass(frozen=True, slots=True)
class Position(Record):
    x: float
    y: float
    z: float


@dataclass(frozen=True, slots=True)
class Player(Record):
    userid: str
    steam_id: str | None = None
    name: str | None = None
    prefab: str | None = None
    admin: bool | None = None
    moderator: bool | None = None
    is_ghost: bool | None = None
    position: Position | None = None
    age: PlayerAge | None = None
    vitals: PlayerVitals | None = None
    state: PlayerDetails | None = None


@dataclass(frozen=True, slots=True)
class Entity(Record):
    prefab: str
    guid: int


@dataclass(frozen=True, slots=True)
class PlayerDetails(Record):
    network_score: int | None
    combat_target: Entity | None
    weapon: Entity | None
    mount: Entity | None
    follower_count: int
    followers: list[Entity]
    skill_xp: int | None
    available_skill_points: int | None
    activated_skills: list[str] | None


@dataclass(frozen=True, slots=True)
class PlayerVitals(Record):
    health: Meter | None
    hunger: Meter | None
    sanity: Meter | None
    temperature: Meter | None
    moisture: Meter | None


@dataclass(frozen=True, slots=True)
class Meter(Record):
    current: float
    maximum: float
    percent: float | None = None
    is_dead: bool | None = None
    is_invincible: bool | None = None


@dataclass(frozen=True, slots=True)
class PlayerAge(Record):
    seconds: float
    days: float
    display_days: float


@dataclass(frozen=True, slots=True)
class PlayerLocation(Record):
    userid: str
    state: PlayerState
    shard: str | None = None
    identity: SessionIdentity | None = None
    player: Player | None = None


@dataclass(frozen=True, slots=True)
class Inventory(Record):
    userid: str
    items: list[Slot[int]]
    equipment: list[Slot[str]]
    active_item: Item | None = None
    overflow: Container | None = None


@dataclass(frozen=True, slots=True)
class Container(Record):
    prefab: str
    guid: int
    slots: list[Slot[int]]


@dataclass(frozen=True, slots=True)
class Slot[T](Record):
    slot: T
    item: Item


@dataclass(frozen=True, slots=True)
class Item(Record):
    prefab: str
    guid: int
    stack_size: int
    skin: str | None = None
    moisture_percent: float | None = None
    uses_percent: float | None = None
    freshness_percent: float | None = None
    fuel_percent: float | None = None
    armor_percent: float | None = None
    charge_percent: float | None = None


@dataclass(frozen=True, slots=True)
class Evaluation(Record):
    output: str
    values: list[LuaValue]
    truncated: bool
    error: LuaError | None = None


@dataclass(frozen=True, slots=True)
class LuaValue(Record):
    type: str
    text: str


@dataclass(frozen=True, slots=True)
class LuaError(Record):
    kind: str
    message: str


class AgentClient:  # ruff: ignore[too-many-public-methods]
    """One Agent connection. Cancelling the wait leaves accepted work running."""

    __slots__ = (
        "_client",
        "announcement_interval",
        "command_timeout",
        "snapshot_limit",
    )

    def __init__(
        self,
        client: _Client,
        *,
        command_timeout: float | None = None,
        announcement_interval: float | None = None,
        snapshot_limit: int | None = None,
    ) -> None:
        self._client = client
        self.command_timeout = command_timeout
        self.announcement_interval = announcement_interval
        self.snapshot_limit = snapshot_limit

    @classmethod
    async def connect(
        cls,
        path: str | PathLike[str],
        *,
        command_timeout: float | None = None,
        announcement_interval: float | None = None,
        snapshot_limit: int | None = None,
    ) -> Self:
        return cls(
            await _Client.connect(path),
            command_timeout=command_timeout,
            announcement_interval=announcement_interval,
            snapshot_limit=snapshot_limit,
        )

    def _timeout(self, timeout: float | None) -> float | None:
        return self.command_timeout if timeout is None else timeout

    async def call(
        self,
        method: str,
        arguments: Mapping[str, Any] | None = None,
        *,
        shard: str | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return the raw Agent response, including Mod extensions."""
        return await self._client.call(
            method, arguments, shard=shard, timeout=self._timeout(timeout)
        )

    async def _request(
        self,
        method: str,
        timeout: float | None,
        model: type[Any] = Any,
        *,
        shard: str | None = None,
        by_shard: bool = False,
        notice: Countdown | _DEFAULT | None = _DEFAULT,
        **values: object,
    ) -> Any:
        arguments = {key: value for key, value in values.items() if value is not None}
        if notice is not _DEFAULT:
            arguments["notice"] = notice
        data = await self._client.call(
            method, arguments, shard=shard, timeout=self._timeout(timeout), typed=True
        )
        if by_shard and shard is None:
            return {row["shard"]: decode(model, row["result"]["value"]) for row in data}
        return decode(model, data)

    async def describe(self) -> Description:
        return await self._client.describe()

    def subscribe(self, kind: Literal["logs", "lifecycle", "events"]) -> Subscription:
        return Subscription(self._client.subscribe(kind))

    async def close(self) -> None:
        await finish(self._client.close())

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.close()

    @overload
    async def get_status(
        self, *, shard: None = None, timeout: float | None = None
    ) -> GameStatus: ...
    @overload
    async def get_status(
        self, *, shard: str, timeout: float | None = None
    ) -> ShardStatus: ...
    async def get_status(
        self, *, shard: str | None = None, timeout: float | None = None
    ) -> GameStatus | ShardStatus:
        return await self._request(
            "status", timeout, GameStatus if shard is None else ShardStatus, shard=shard
        )

    async def start(self, *, timeout: float | None = None) -> GameStatus:
        return await self._request("start", timeout, GameStatus)

    async def stop(
        self,
        *,
        notice: Countdown | _DEFAULT | None = _DEFAULT,
        timeout: float | None = None,
    ) -> StopResult:
        """Omit notice for the default countdown, or pass None to skip it."""
        return await self._request("stop", timeout, StopResult, notice=notice)

    async def gentleman_shutdown(
        self,
        *,
        message: str | None = None,
        interval: float | None = None,
        delay: float | None = None,
        timeout: float | None = None,
    ) -> StopResult:
        return await self._request(
            "gentleman_shutdown",
            timeout,
            StopResult,
            message=message,
            interval=interval,
            delay=delay,
        )

    async def kill(self, *, timeout: float | None = None) -> StopResult:
        return await self._request("kill", timeout, StopResult)

    async def restart(
        self,
        *,
        notice: Countdown | _DEFAULT | None = _DEFAULT,
        timeout: float | None = None,
    ) -> RestartResult:
        return await self._request("restart", timeout, RestartResult, notice=notice)

    async def update_mods(
        self,
        *,
        restart: bool | None = None,
        notice: Countdown | _DEFAULT | None = _DEFAULT,
        timeout: float | None = None,
    ) -> QueuedUpdate:
        return await self._request(
            "update_mods", timeout, QueuedUpdate, restart=restart, notice=notice
        )

    async def get_config(self, *, timeout: float | None = None) -> ClusterConfig:
        data = await self._request("read_configuration", timeout)
        return ClusterConfig.from_dict(data["cluster"])

    async def replace_config(
        self,
        source: ConfigSource,
        *,
        replace_permissions: bool | None = None,
        timeout: float | None = None,
    ) -> ConfigChanges:
        return await self._request(
            "configure",
            timeout,
            ConfigChanges,
            configuration=await _cluster(source),
            replace_permissions=replace_permissions,
        )

    async def patch_config(
        self, settings: ClusterSettings, *, timeout: float | None = None
    ) -> ConfigChanges:
        changes = await self._client.patch_config(
            settings._native,  # ruff: ignore[private-member-access]
            timeout=self._timeout(timeout),
        )
        return ConfigChanges.from_dict(changes)

    async def edit_fields(
        self,
        changes: Sequence[tuple[str, object]] = (),
        *,
        unset: Sequence[str] = (),
        timeout: float | None = None,
    ) -> ConfigChanges:
        """Edit room fields using JSON pointers rooted at /cluster or /policy."""
        return await self._request(
            "edit_configuration", timeout, ConfigChanges, changes=changes, unset=unset
        )

    async def get_policy(self, *, timeout: float | None = None) -> Policy:
        data = await self._request("read_configuration", timeout)
        return Policy.from_dict(data["policy"])

    async def set_policy(
        self, policy: Policy, *, timeout: float | None = None
    ) -> Policy:
        return await self._request("set_policy", timeout, Policy, policy=policy)

    async def execute(
        self, source: str, *, shard: str, timeout: float | None = None
    ) -> str:
        return await self._request("execute", timeout, source=source, shard=shard)

    async def execute_json(
        self, source: str, *, shard: str, timeout: float | None = None
    ) -> Any:
        return await self._request("execute_json", timeout, source=source, shard=shard)

    async def evaluate(
        self, source: str, *, shard: str, timeout: float | None = None
    ) -> Evaluation:
        return await self._request(
            "evaluate", timeout, Evaluation, source=source, shard=shard
        )

    async def execute_all(
        self, source: str, *, timeout: float | None = None
    ) -> dict[str, str]:
        return await self._request(
            "execute_all", timeout, str, source=source, by_shard=True
        )

    async def announce(
        self,
        message: str,
        *,
        count: int | None = None,
        interval: float | None = None,
        timeout: float | None = None,
    ) -> bool:
        if interval is None:
            interval = self.announcement_interval
        return await self._request(
            "announce", timeout, message=message, count=count, interval=interval
        )

    async def save(self, *, timeout: float | None = None) -> bool:
        return await self._request("save", timeout)

    async def save_map_snapshot(self, *, timeout: float | None = None) -> SaveReceipt:
        return await self._request("save_map_snapshot", timeout, SaveReceipt)

    @overload
    async def pause(
        self, paused: bool, *, shard: None = None, timeout: float | None = None
    ) -> dict[str, bool]: ...
    @overload
    async def pause(
        self, paused: bool, *, shard: str, timeout: float | None = None
    ) -> bool: ...
    async def pause(
        self, paused: bool, *, shard: str | None = None, timeout: float | None = None
    ) -> dict[str, bool] | bool:
        return await self._request(
            "pause", timeout, bool, paused=paused, shard=shard, by_shard=True
        )

    async def reset(self, *, timeout: float | None = None) -> SnapshotRecord:
        return await self._request("reset", timeout, SnapshotRecord)

    async def rollback(
        self, *, count: int | None = None, timeout: float | None = None
    ) -> SnapshotRecord:
        return await self._request("rollback", timeout, SnapshotRecord, count=count)

    async def rollback_to_day(
        self, day: int, *, timeout: float | None = None
    ) -> SnapshotRecord:
        return await self._request("rollback_to_day", timeout, SnapshotRecord, day=day)

    async def rollback_to_snapshot(
        self, session_id: str, snapshot_id: int, *, timeout: float | None = None
    ) -> None:
        await self._request(
            "rollback_to_snapshot",
            timeout,
            session_id=session_id,
            snapshot_id=snapshot_id,
        )

    async def regenerate(
        self,
        *,
        seeds: Mapping[str, int] | None = None,
        expected_session_id: str | None = None,
        require_empty: bool | None = None,
        timeout: float | None = None,
    ) -> bool:
        """Regenerate the room with optional one-time seeds keyed by shard directory.

        Omitted shards choose their own seeds.

        Returns:
            False if an occupied room prevented regeneration, otherwise True.
        """
        result = await self._request(
            "regenerate",
            timeout,
            seeds=dict(seeds) if seeds is not None else None,
            expected_session_id=expected_session_id,
            require_empty=require_empty,
        )
        return result is None

    async def regenerate_shard(
        self,
        *,
        shard: str,
        seed: int | None = None,
        preserve_settings: bool | None = None,
        timeout: float | None = None,
    ) -> None:
        """Regenerate only this shard, optionally choosing its next seed."""
        await self._request(
            "regenerate_shard",
            timeout,
            shard=shard,
            seed=seed,
            preserve_settings=preserve_settings,
        )

    async def list_snapshots(
        self,
        *,
        limit: int | None = None,
        before: int | None = None,
        shard: str | None = None,
        timeout: float | None = None,
    ) -> SnapshotList:
        if limit is None:
            limit = self.snapshot_limit
        return await self._request(
            "list_snapshots",
            timeout,
            SnapshotList,
            limit=limit,
            before=before,
            shard=shard,
        )

    async def get_room(self, *, shard: str, timeout: float | None = None) -> Room:
        return await self._request("room", timeout, Room, shard=shard)

    async def get_world(self, *, shard: str, timeout: float | None = None) -> World:
        return await self._request("world", timeout, World, shard=shard)

    async def get_runtime(self, *, shard: str, timeout: float | None = None) -> Runtime:
        return await self._request("runtime", timeout, Runtime, shard=shard)

    async def get_connected_shards(
        self, *, shard: str, timeout: float | None = None
    ) -> list[ConnectedShard]:
        return await self._request(
            "connected_shards", timeout, list[ConnectedShard], shard=shard
        )

    @overload
    async def get_health(
        self, *, shard: None = None, timeout: float | None = None
    ) -> dict[str, Health]: ...
    @overload
    async def get_health(
        self, *, shard: str, timeout: float | None = None
    ) -> Health: ...
    async def get_health(
        self, *, shard: str | None = None, timeout: float | None = None
    ) -> dict[str, Health] | Health:
        return await self._request(
            "health", timeout, Health, shard=shard, by_shard=True
        )

    @overload
    async def get_presence(
        self, *, shard: None = None, timeout: float | None = None
    ) -> dict[str, Presence]: ...
    @overload
    async def get_presence(
        self, *, shard: str, timeout: float | None = None
    ) -> Presence: ...
    async def get_presence(
        self, *, shard: str | None = None, timeout: float | None = None
    ) -> dict[str, Presence] | Presence:
        return await self._request(
            "presence", timeout, Presence, shard=shard, by_shard=True
        )

    @overload
    async def list_mods(
        self, *, shard: None = None, timeout: float | None = None
    ) -> dict[str, list[Mod]]: ...
    @overload
    async def list_mods(
        self, *, shard: str, timeout: float | None = None
    ) -> list[Mod]: ...
    async def list_mods(
        self, *, shard: str | None = None, timeout: float | None = None
    ) -> dict[str, list[Mod]] | list[Mod]:
        return await self._request(
            "mods", timeout, list[Mod], shard=shard, by_shard=True
        )

    @overload
    async def list_players(
        self, *, shard: None = None, timeout: float | None = None
    ) -> dict[str, list[Player]]: ...
    @overload
    async def list_players(
        self, *, shard: str, timeout: float | None = None
    ) -> list[Player]: ...
    async def list_players(
        self, *, shard: str | None = None, timeout: float | None = None
    ) -> dict[str, list[Player]] | list[Player]:
        return await self._request(
            "list_players", timeout, list[Player], shard=shard, by_shard=True
        )

    @overload
    async def get_player(
        self, userid: str, *, shard: None = None, timeout: float | None = None
    ) -> PlayerLocation: ...
    @overload
    async def get_player(
        self, userid: str, *, shard: str, timeout: float | None = None
    ) -> Player | None: ...
    async def get_player(
        self, userid: str, *, shard: str | None = None, timeout: float | None = None
    ) -> PlayerLocation | Player | None:
        return await self._request(
            "get_player",
            timeout,
            PlayerLocation if shard is None else Player,
            userid=userid,
            shard=shard,
        )

    async def get_inventory(
        self, userid: str, *, shard: str | None = None, timeout: float | None = None
    ) -> Inventory | None:
        return await self._request(
            "inventory", timeout, Inventory, userid=userid, shard=shard
        )

    async def kick(self, userid: str, *, timeout: float | None = None) -> bool:
        """Disconnect a client, including character selection and loading."""
        return await self._request("kick", timeout, userid=userid)

    async def ban(
        self, userid: str, *, seconds: int | None = None, timeout: float | None = None
    ) -> None:
        """Passing seconds=None replaces any timed ban with a permanent ban."""
        await self._request("ban", timeout, userid=userid, seconds=seconds)

    async def unban(self, userid: str, *, timeout: float | None = None) -> None:
        """Remove a permanent ban. Native temporary bans expire on their own."""
        await self._request("unban", timeout, userid=userid)

    async def whitelist(self, userid: str, *, timeout: float | None = None) -> None:
        await self._request("whitelist", timeout, userid=userid)

    async def unwhitelist(self, userid: str, *, timeout: float | None = None) -> None:
        await self._request("unwhitelist", timeout, userid=userid)

    async def set_admin(
        self, userid: str, *, enabled: bool, timeout: float | None = None
    ) -> None:
        await self._request("set_admin", timeout, userid=userid, enabled=enabled)

    async def is_blocked(self, userid: str, *, timeout: float | None = None) -> bool:
        """Read permanent blacklist membership. Temporary bans are excluded."""
        return await self._request("is_blocked", timeout, userid=userid)

    async def is_admin(self, userid: str, *, timeout: float | None = None) -> bool:
        return await self._request("is_admin", timeout, userid=userid)

    async def is_whitelisted(
        self, userid: str, *, timeout: float | None = None
    ) -> bool:
        return await self._request("is_whitelisted", timeout, userid=userid)

    async def get_blocklist(self, *, timeout: float | None = None) -> list[str]:
        """Read permanent blacklist membership. Temporary bans are excluded."""
        return await self._request("blocklist", timeout)

    async def get_permissions(self, *, timeout: float | None = None) -> Permissions:
        """Read stored permission IDs. Temporary bans are excluded."""
        return await self._request("read_permissions", timeout, Permissions)

    async def set_vitals(
        self,
        userid: str,
        *,
        health: float | None = None,
        hunger: float | None = None,
        sanity: float | None = None,
        temperature: float | None = None,
        moisture: float | None = None,
        shard: str | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._request(
            "set_vitals",
            timeout,
            userid=userid,
            health=health,
            hunger=hunger,
            sanity=sanity,
            temperature=temperature,
            moisture=moisture,
            shard=shard,
        )

    async def kill_player(
        self, userid: str, *, shard: str | None = None, timeout: float | None = None
    ) -> bool:
        return await self._request("kill_player", timeout, userid=userid, shard=shard)

    async def revive(
        self, userid: str, *, shard: str | None = None, timeout: float | None = None
    ) -> bool:
        return await self._request("revive", timeout, userid=userid, shard=shard)

    async def despawn(
        self, userid: str, *, shard: str | None = None, timeout: float | None = None
    ) -> bool:
        return await self._request("despawn", timeout, userid=userid, shard=shard)

    async def migrate(
        self,
        userid: str,
        shard_id: str,
        *,
        portal_id: int | None = None,
        shard: str | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._request(
            "migrate",
            timeout,
            userid=userid,
            shard_id=shard_id,
            portal_id=portal_id,
            shard=shard,
        )

    async def teleport(
        self,
        userid: str,
        x: float,
        y: float,
        z: float,
        *,
        shard: str | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._request(
            "teleport", timeout, userid=userid, x=x, y=y, z=z, shard=shard
        )

    async def give(
        self,
        userid: str,
        item: str,
        *,
        count: int | None = None,
        shard: str | None = None,
        timeout: float | None = None,
    ) -> int:
        return await self._request(
            "give", timeout, userid=userid, item=item, count=count, shard=shard
        )

    async def remove(
        self,
        userid: str,
        item: str,
        *,
        count: int | None = None,
        shard: str | None = None,
        timeout: float | None = None,
    ) -> int:
        return await self._request(
            "remove", timeout, userid=userid, item=item, count=count, shard=shard
        )

    async def list_vote_commands(
        self, *, timeout: float | None = None
    ) -> list[VoteCommand]:
        return await self._request("list_vote_commands", timeout, list[VoteCommand])

    async def get_vote(self, *, timeout: float | None = None) -> VoteStatus:
        return await self._request("get_vote", timeout, VoteStatus)

    async def start_vote(
        self,
        command: str,
        *,
        starter_userid: str,
        target_userid: str | None = None,
        timeout: float | None = None,
    ) -> VoteStatus:
        """Start a vote using native access, player count and cooldown rules."""
        return await self._request(
            "start_vote",
            timeout,
            VoteStatus,
            command=command,
            starter_userid=starter_userid,
            target_userid=target_userid,
        )

    async def cancel_vote(self, *, timeout: float | None = None) -> bool:
        """Cancel the current vote and return False when no vote is active."""
        return await self._request("cancel_vote", timeout)

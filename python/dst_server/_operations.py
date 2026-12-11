# ruff: file-ignore[async-function-with-timeout]
"""Typed requests, status snapshots and operation outcomes for room management."""

from abc import ABC, abstractmethod
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field, fields
from typing import (
    TYPE_CHECKING,
    Any,
    ClassVar,
    Literal,
    NotRequired,
    TypedDict,
    cast,
    overload,
)

from ._records import Failure, Record, error
from .identity import RoomId
lazy from ._native import _snapshot
lazy from .config import Policy
lazy from .rooms import RoomInfo

if TYPE_CHECKING:
    from ._native import _OperationSnapshot


type OutcomeState = Literal["done", "failed", "unknown", "not_started"]
type _WireOutcome[T] = tuple[
    int, OutcomeState, bool | None, T | None, dict[str, Any] | None
]


@dataclass(frozen=True, slots=True)
class RoomOutcome[T](Record):
    """Host acceptance is independent of the observed completion state."""

    room_id: RoomId
    state: OutcomeState
    submitted: bool | None
    value: T | None = None
    error: Failure | None = None

    @property
    def number(self) -> int:
        return self.room_id.number


@dataclass(frozen=True, slots=True)
class ServiceState(Record):
    load: str
    active: str
    sub: str
    job_id: int


@dataclass(frozen=True, slots=True)
class UnitStatus(ServiceState):
    name: str
    result: str
    exec_main_code: int | None
    exec_main_status: int | None
    restart: str | None
    restart_usec: str | None
    start_limit_interval_usec: str | None
    start_limit_burst: int | None
    restart_prevent_exit_status: str | None


@dataclass(frozen=True, slots=True)
class Schedule(Record):
    open: bool
    opening_id: str | None
    next_change: str | None


@dataclass(frozen=True, slots=True)
class ModTarget(Record):
    version: str
    shards: list[str]


@dataclass(frozen=True, slots=True)
class ModOrigin(Record):
    operation_id: str
    source: Literal["rpc", "manual", "mod_auto"]


@dataclass(frozen=True, slots=True)
class ModPhase(Record):
    state: Literal[
        "idle",
        "pending",
        "announcing",
        "stopping",
        "updating",
        "verifying",
        "retry",
        "failed",
    ]
    deadline: str | None = None
    next_notice: str | None = None
    not_before: str | None = None


@dataclass(frozen=True, slots=True)
class Maintenance(Record):
    phase: ModPhase
    attempts: int
    manual: bool
    resume_game: bool
    targets: dict[str, ModTarget]
    error: str | None
    origin: ModOrigin | None


@dataclass(frozen=True, slots=True)
class ModVersions(Record):
    loaded: dict[str, str]
    declared: str | None


@dataclass(frozen=True, slots=True)
class ModCheck(Record):
    checked_at: str | None
    targets: dict[str, ModTarget]
    versions: dict[str, ModVersions]
    unavailable: dict[str, str]
    error: str | None


@dataclass(frozen=True, slots=True)
class RecordedLoad(Record):
    session_id: str
    world_file: str
    sha256: str


@dataclass(frozen=True, slots=True)
class SavedShard(Record):
    session_id: str
    snapshot_id: int
    world_file: str


@dataclass(frozen=True, slots=True)
class ShardPlan(Record):
    original: SavedShard
    target: SavedShard
    before: str
    after: str


@dataclass(frozen=True, slots=True)
class FixedTarget(Record):
    snapshot_id: int
    shards: dict[str, ShardPlan]


@dataclass(frozen=True, slots=True)
class Recovery(Record):
    phase: Literal["clear", "observed", "confirmed", "pinned", "used"]
    files: dict[str, RecordedLoad] | None = None
    rollback_before: int | None = None
    shards: list[str] | None = None
    target: FixedTarget | None = None


@dataclass(frozen=True, slots=True)
class StreamLoss(Record):
    source_gaps: int
    relay_dropped: int
    observation_failed: int


@dataclass(frozen=True, slots=True)
class QueueStats(Record):
    accepted: int
    pending_records: int
    pending_bytes: int
    closed: bool


@dataclass(frozen=True, slots=True)
class StreamStats(QueueStats):
    invalid: int
    too_large: int
    byte_full: int


@dataclass(frozen=True, slots=True)
class LocalOutputStats(QueueStats):
    queued_records: int
    written: int
    dropped: int
    queue_full: int
    byte_full: int
    closed_dropped: int
    write_failed: int


@dataclass(frozen=True, slots=True)
class ExportStats(QueueStats):
    exported: int
    rejected: int
    failed: int
    timed_out: int
    shutdown_dropped: int
    invalid: int
    too_large: int
    queue_full: int
    queue_bytes_full: int
    closed_dropped: int
    retries: int
    last_error: str | None


@dataclass(frozen=True, slots=True)
class OutputStats(Record):
    """Counters in reply, lifecycle, stdout, stderr order."""

    dropped: list[int]
    oversized: list[int]
    read_errors: list[int]


type RejectionReason = Literal[
    "length",
    "json_eof",
    "json_syntax",
    "json_data",
    "json_io",
    "complexity",
    "schema",
    "nonce",
    "generation",
    "sequence",
]


@dataclass(frozen=True, slots=True)
class JsonPosition(Record):
    line: int
    column: int


@dataclass(frozen=True, slots=True)
class TelemetryRejection(Record):
    source: Literal["reply", "lifecycle", "stdout", "stderr"]
    bytes: int | None
    reason: RejectionReason
    position: JsonPosition | None


@dataclass(frozen=True, slots=True)
class ReceiverStats(Record):
    rejections: dict[RejectionReason, int]
    last_rejection: TelemetryRejection | None


@dataclass(frozen=True, slots=True)
class TelemetryStats(Record):
    streams: StreamLoss
    rpc: dict[Literal["logs", "lifecycle", "events"], StreamStats]
    local_output: LocalOutputStats
    processes: dict[str, OutputStats]
    receivers: dict[str, ReceiverStats]
    exporter: ExportStats | None
    statistics_error: str | None = None


@dataclass(frozen=True, slots=True)
class AgentStatus(Record):
    policy: Policy
    schedule: Schedule
    maintenance: Maintenance
    recovery: Recovery
    ready: bool
    requires_container_restart: bool
    error: str | None
    mod_check: ModCheck
    telemetry: TelemetryStats


type Phase = Literal[
    "stopped", "preparing", "starting", "running", "stopping", "failed"
]


@dataclass(frozen=True, slots=True)
class Readiness(Record):
    process_running: bool
    world_loaded: bool
    control_ready: bool
    missing_shards: list[str]


@dataclass(frozen=True, slots=True)
class SessionIdentity(Record):
    session_id: str
    process_id: str
    generation: int


@dataclass(frozen=True, slots=True)
class ShardStatus(Record):
    name: str
    is_master: bool
    phase: Phase
    pid: int | None
    identity: SessionIdentity | None
    readiness: Readiness
    error: Failure | None


@dataclass(frozen=True, slots=True)
class Target(Record):
    scope: Literal["room", "shard"]
    shard: str | None = None


@dataclass(frozen=True, slots=True)
class OperationStatus(Record):
    id: str
    method: str
    target: Target
    started_at_ns: int
    completed_at_ns: int | None
    error: str | None


@dataclass(frozen=True, slots=True)
class OperationHistory(Record):
    current: OperationStatus | None
    last: OperationStatus | None


@dataclass(frozen=True, slots=True)
class GameStatus(Record):
    phase: Phase
    master: str
    shards: list[ShardStatus]
    operations: OperationHistory
    error: Failure | None
    agent: AgentStatus


@dataclass(frozen=True, slots=True)
class HostStatus(ServiceState):
    number: int
    desired: bool | None
    running: bool
    units: dict[str, UnitStatus]
    game: GameStatus | None
    policy: Policy | None
    schedule: Schedule | None
    maintenance: Maintenance | None
    recovery: Recovery | None
    error: str | None
    configuration_error: str | None


@dataclass(frozen=True, slots=True)
class DiagnosticRecord(Record):
    fields: dict[str, object]


@dataclass(frozen=True, slots=True)
class DiagnosticLogs(Record):
    records: list[DiagnosticRecord]
    next_cursor: str | None
    has_more: bool
    diagnostics: str
    diagnostics_truncated: bool


@dataclass(frozen=True, slots=True)
class Diagnosis(HostStatus):
    logs: DiagnosticLogs | None = None
    logs_error: str | None = None


type LifecycleAction = Literal["start", "stop", "restart"]


@dataclass(frozen=True, slots=True)
class Submission(Record):
    number: int
    action: LifecycleAction
    waiting: Literal[True]


@dataclass(frozen=True, slots=True)
class ModUpdate(Record):
    restarted: bool
    verification_pending: bool


@dataclass(frozen=True, slots=True)
class Permissions(Record):
    adminlist: list[str]
    blocklist: list[str]
    whitelist: list[str]


class Countdown(TypedDict, closed=True):
    template: str
    delay: NotRequired[float]
    interval: NotRequired[float]
    parameters: NotRequired[Mapping[str, str | int | float]]


@dataclass(frozen=True, slots=True)
class _Prepared[T]:
    snapshot: _OperationSnapshot
    decode: Callable[[Any], T]

    def tracked(self) -> _Prepared[T]:
        return _Prepared(self.snapshot.tracked(), self.decode)


@dataclass(frozen=True, slots=True)
class Operation[T]:
    """A request whose reply type is preserved through batch dispatch."""

    _name: ClassVar[str]
    _output: ClassVar[type[Record] | None] = None

    def _arguments(self) -> dict[str, object]:
        return {
            field.name: value
            for field in fields(self)
            if (value := getattr(self, field.name)) is not None
        }

    @classmethod
    def _decode(cls, raw: Any) -> T:
        return cast("T", cls._output.from_dict(raw) if cls._output else raw)

    def _prepare(
        self, *, remote: bool, lifecycle_timeout: float | None
    ) -> _Prepared[T]:
        arguments = self._arguments()
        if lifecycle_timeout is not None and isinstance(self, (_Lifecycle, WaitReady)):
            arguments.setdefault("timeout", lifecycle_timeout)
        try:
            snapshot = _snapshot({"operation": self._name, **arguments}, remote)
        except (TypeError, ValueError, OverflowError) as cause:
            raise error(code="invalid", message=str(cause)) from cause
        return _Prepared(snapshot, self._decode)


@dataclass(frozen=True, slots=True)
class GetStatus(Operation[HostStatus]):
    _name = "status"
    _output = HostStatus
    game: bool = True


@dataclass(frozen=True, slots=True)
class GetPublicInfo(Operation["RoomInfo"]):
    _name = "public_info"
    address: str | None = None

    @classmethod
    def _decode(cls, raw: Any) -> RoomInfo:
        return RoomInfo.from_dict(raw)


class GetPolicy(Operation["Policy"]):
    _name = "status"

    @classmethod
    def _decode(cls, raw: Any) -> Policy:
        if raw["policy"] is None:
            raise error(code="not_ready", message="room policy is unavailable")
        return Policy.from_dict(raw["policy"])


class GetModCheck(Operation[ModCheck]):
    """Read the most recent Workshop comparison from the Agent."""

    _name = "status"

    @classmethod
    def _decode(cls, raw: Any) -> ModCheck:
        if raw["game"] is None:
            raise error(code="not_ready", message="room Agent is unavailable")
        return ModCheck.from_dict(raw["game"]["agent"]["mod_check"])


class Diagnose(Operation[Diagnosis]):
    _name = "diagnose"
    _output = Diagnosis


type _LifecycleReply = HostStatus | Submission


@dataclass(frozen=True, slots=True)
class _Lifecycle[T: _LifecycleReply](Operation[T]):
    wait: bool = True
    timeout: float | None = None

    if TYPE_CHECKING:

        @overload
        def __init__(
            self: _Lifecycle[HostStatus],
            wait: Literal[True] = True,
            timeout: float | None = None,
        ) -> None: ...
        @overload
        def __init__(
            self: _Lifecycle[Submission],
            wait: Literal[False],
            timeout: float | None = None,
        ) -> None: ...
        @overload
        def __init__(
            self: _Lifecycle[_LifecycleReply], wait: bool, timeout: float | None = None
        ) -> None: ...

    @classmethod
    def _decode(cls, raw: Any) -> T:
        reply = Submission if "action" in raw else HostStatus
        return cast("T", reply.from_dict(raw))


class Start[T: _LifecycleReply](_Lifecycle[T]):
    _name = "start"


class Stop[T: _LifecycleReply](_Lifecycle[T]):
    _name = "stop"


class Restart[T: _LifecycleReply](_Lifecycle[T]):
    _name = "restart"


@dataclass(frozen=True, slots=True)
class WaitReady(Operation[HostStatus]):
    _name = "wait_ready"
    _output = HostStatus
    timeout: float | None = None


@dataclass(frozen=True, slots=True)
class GentlemanShutdown(Operation[HostStatus]):
    _name = "gentleman_shutdown"
    _output = HostStatus
    message: str | None = None
    interval: float | None = None
    delay: float | None = None


@dataclass(frozen=True, slots=True)
class UpdateMods(Operation[ModUpdate]):
    _name = "update_mods"
    _output = ModUpdate
    restart: bool = False
    notice: Countdown | None = None


@dataclass(frozen=True, slots=True)
class SetPolicy(Operation[None]):
    _name = "set_policy"
    policy: Policy


@dataclass(frozen=True, slots=True)
class Edit(Operation[None]):
    _name = "edit"
    changes: Sequence[tuple[str, object]] = field(default=(), repr=False)
    unset: Sequence[str] = ()


@dataclass(frozen=True, slots=True)
class Call(Operation[Any]):
    """Advanced access to the room RPC methods permitted by this host."""

    _name = "call"
    method: str
    arguments: Mapping[str, object] | None = field(default=None, repr=False)

    def _arguments(self) -> dict[str, object]:
        if self.arguments is not None and not isinstance(self.arguments, Mapping):
            raise error(code="invalid", message="arguments must be an object")
        return {
            "request": {
                "method": self.method,
                "arguments": self.arguments if self.arguments is not None else {},
            }
        }


class _Operations[R](ABC):
    """Hosts address rooms by number and managers by RoomId."""

    @abstractmethod
    async def operate[T](self, room: R, operation: Operation[T]) -> T: ...

    async def call(
        self, room: R, method: str, arguments: Mapping[str, object] | None = None
    ) -> Any:
        return await self.operate(room, Call(method, arguments))

    async def get_status(self, room: R, *, game: bool = True) -> HostStatus:
        return await self.operate(room, GetStatus(game))

    async def get_public_info(self, room: R, address: str | None = None) -> RoomInfo:
        return await self.operate(room, GetPublicInfo(address))

    async def get_policy(self, room: R) -> Policy:
        return await self.operate(room, GetPolicy())

    async def set_policy(self, room: R, policy: Policy) -> None:
        await self.operate(room, SetPolicy(policy))

    async def get_mod_check(self, room: R) -> ModCheck:
        return await self.operate(room, GetModCheck())

    async def update_mods(
        self, room: R, *, restart: bool = False, notice: Countdown | None = None
    ) -> ModUpdate:
        return await self.operate(room, UpdateMods(restart, notice))

    async def gentleman_shutdown(
        self,
        room: R,
        message: str | None = None,
        *,
        interval: float | None = None,
        delay: float | None = None,
    ) -> HostStatus:
        return await self.operate(room, GentlemanShutdown(message, interval, delay))

    async def wait_ready(self, room: R, *, timeout: float | None = None) -> HostStatus:
        return await self.operate(room, WaitReady(timeout))

    @overload
    async def start(
        self, room: R, *, wait: Literal[True] = True, timeout: float | None = None
    ) -> HostStatus: ...

    @overload
    async def start(
        self, room: R, *, wait: Literal[False], timeout: float | None = None
    ) -> Submission: ...

    async def start(
        self, room: R, *, wait: bool = True, timeout: float | None = None
    ) -> _LifecycleReply:
        return await self.operate(room, Start(wait, timeout))

    @overload
    async def stop(
        self, room: R, *, wait: Literal[True] = True, timeout: float | None = None
    ) -> HostStatus: ...

    @overload
    async def stop(
        self, room: R, *, wait: Literal[False], timeout: float | None = None
    ) -> Submission: ...

    async def stop(
        self, room: R, *, wait: bool = True, timeout: float | None = None
    ) -> _LifecycleReply:
        return await self.operate(room, Stop(wait, timeout))

    @overload
    async def restart(
        self, room: R, *, wait: Literal[True] = True, timeout: float | None = None
    ) -> HostStatus: ...

    @overload
    async def restart(
        self, room: R, *, wait: Literal[False], timeout: float | None = None
    ) -> Submission: ...

    async def restart(
        self, room: R, *, wait: bool = True, timeout: float | None = None
    ) -> _LifecycleReply:
        return await self.operate(room, Restart(wait, timeout))


def outcomes[T, U](
    node: str, rows: list[_WireOutcome[T]], decode: Callable[[T], U]
) -> list[RoomOutcome[U]]:
    return [
        RoomOutcome(
            RoomId(node, number),
            state,
            submitted,
            value=decode(value) if value is not None else None,
            error=Failure.from_dict(failure) if failure is not None else None,
        )
        for number, state, submitted, value, failure in rows
    ]

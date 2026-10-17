"""Requests and results for room management."""

from typing import Literal, NotRequired, TypedDict
lazy from collections.abc import Mapping, Sequence

lazy from .settings import Configuration, _DailyWindow

type _Windows = list[_DailyWindow]
type PolicyInput = Configuration | Mapping[str, object]


class _Error(TypedDict):
    code: str
    message: str


class HostError(_Error, closed=True):
    """An invalid batch entry can omit details when there is no further context."""

    details: NotRequired[object]


class RoomError(_Error, closed=True):
    details: object


class _Success[T](TypedDict, closed=True):
    ok: Literal[True]
    value: T


class _Failure(TypedDict, closed=True):
    ok: Literal[False]
    error: HostError


type OperationResult[T] = _Success[T] | _Failure


class RoomOutcome[T](TypedDict, closed=True):
    number: int
    result: OperationResult[T]


class _ServiceState(TypedDict):
    load: str
    active: str
    sub: str
    job_id: int


class UnitStatus(_ServiceState, closed=True):
    name: str
    result: str
    exec_main_code: int | None
    exec_main_status: int | None
    restart: str | None
    restart_usec: str | None
    start_limit_interval_usec: str | None
    start_limit_burst: int | None
    restart_prevent_exit_status: str | None


class _Policy(TypedDict, closed=True):
    timezone: str
    schedule: _Windows
    mod_auto_update: bool
    idle_regeneration: bool


class _Schedule(TypedDict, closed=True):
    open: bool
    opening_id: str | None
    next_change: str | None


class _ModTarget(TypedDict, closed=True):
    version: str
    shards: list[str]


class _ModOrigin(TypedDict, closed=True):
    operation_id: str
    source: Literal["rpc", "manual", "mod_auto"]


class _ModPhase(TypedDict, closed=True):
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
    deadline: NotRequired[str]
    next_notice: NotRequired[str]
    not_before: NotRequired[str]


class _Maintenance(TypedDict, closed=True):
    phase: _ModPhase
    attempts: int
    manual: bool
    resume_game: bool
    targets: dict[str, _ModTarget]
    error: str | None
    origin: _ModOrigin | None


class _ModVersions(TypedDict, closed=True):
    loaded: dict[str, str]
    declared: str | None


class _ModCheck(TypedDict, closed=True):
    checked_at: str | None
    targets: dict[str, _ModTarget]
    versions: dict[str, _ModVersions]
    unavailable: dict[str, str]
    error: str | None


class _RecordedLoad(TypedDict, closed=True):
    session_id: str
    world_file: str
    sha256: NotRequired[str]


class _Recovery(TypedDict, closed=True):
    """The Host preserves legacy recovery records while an older Agent owns them."""

    closed: str | None
    phase: NotRequired[Literal["clear", "observed", "confirmed", "pinned", "used"]]
    files: NotRequired[dict[str, _RecordedLoad]]
    rollback_before: NotRequired[int]
    shards: NotRequired[list[str]]
    target: NotRequired[object]
    restarts_used: NotRequired[int]
    last_open_window_ms: NotRequired[int | None]
    retry: NotRequired[object]
    last_failure: NotRequired[object]
    failed: NotRequired[dict[str, _RecordedLoad]]
    confirmed: NotRequired[bool]
    used: NotRequired[bool]


class _StreamLoss(TypedDict, closed=True):
    source_gaps: int
    relay_dropped: int
    observation_failed: int


class _QueueStats(TypedDict):
    accepted: int
    pending_records: int
    pending_bytes: int
    closed: bool


class _StreamStats(_QueueStats, closed=True):
    invalid: int
    too_large: int
    byte_full: int


class _LocalOutputStats(_QueueStats, closed=True):
    queued_records: int
    written: int
    dropped: int
    queue_full: int
    byte_full: int
    closed_dropped: int
    write_failed: int


class _ExportStats(_QueueStats, closed=True):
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


class _OutputStats(TypedDict, closed=True):
    """Counters in reply, lifecycle, stdout, stderr order."""

    dropped: list[int]
    oversized: list[int]
    read_errors: list[int]


type _RejectionReason = Literal[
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


class _JsonPosition(TypedDict, closed=True):
    line: int
    column: int


class _TelemetryRejection(TypedDict, closed=True):
    source: Literal["reply", "lifecycle", "stdout", "stderr"]
    bytes: int | None
    reason: _RejectionReason
    position: _JsonPosition | None


class _ReceiverStats(TypedDict, closed=True):
    rejections: dict[_RejectionReason, int]
    last_rejection: _TelemetryRejection | None


class _TelemetryStats(TypedDict, closed=True):
    streams: _StreamLoss
    rpc: dict[Literal["logs", "lifecycle", "events"], _StreamStats]
    local_output: _LocalOutputStats
    processes: dict[str, _OutputStats]
    receivers: dict[str, _ReceiverStats]
    exporter: _ExportStats | None


class _AgentStatus(TypedDict, closed=True):
    policy: _Policy
    schedule: _Schedule
    maintenance: _Maintenance
    recovery: _Recovery
    ready: bool
    requires_container_restart: bool
    error: str | None
    mod_check: _ModCheck
    telemetry: _TelemetryStats


type _Phase = Literal[
    "stopped", "preparing", "starting", "running", "stopping", "failed"
]


class _Readiness(TypedDict, closed=True):
    process_running: bool
    world_loaded: bool
    control_ready: bool
    missing_shards: list[str]


class _SessionIdentity(TypedDict, closed=True):
    session_id: str
    process_id: str
    generation: int


class _ShardStatus(TypedDict, closed=True):
    name: str
    is_master: bool
    phase: _Phase
    pid: int | None
    identity: _SessionIdentity | None
    readiness: _Readiness
    error: RoomError | None


class _Target(TypedDict, closed=True):
    scope: Literal["room", "shard"]
    shard: NotRequired[str]


class _OperationStatus(TypedDict, closed=True):
    id: str
    method: str
    target: _Target
    started_at_ns: int
    completed_at_ns: int | None
    error: str | None


class _OperationHistory(TypedDict, closed=True):
    current: _OperationStatus | None
    last: _OperationStatus | None


class GameStatus(TypedDict, closed=True):
    phase: _Phase
    master: str
    shards: list[_ShardStatus]
    operations: _OperationHistory
    error: RoomError | None
    agent: _AgentStatus


class _Status(_ServiceState):
    number: int
    desired: bool | None
    running: bool
    units: dict[str, UnitStatus]
    game: GameStatus | None
    policy: _Policy | None
    schedule: _Schedule | None
    maintenance: _Maintenance | None
    recovery: _Recovery | None
    error: str | None
    configuration_error: str | None


class HostStatus(_Status, closed=True):
    """Service state with optional game and control snapshots."""


class _JournalRecord(TypedDict, closed=True):
    fields: dict[str, object]


class _JournalResult(TypedDict, closed=True):
    records: list[_JournalRecord]
    next_cursor: str | None
    has_more: bool
    diagnostics: str
    diagnostics_truncated: bool


class _WithLogs(_Status, closed=True):
    logs: _JournalResult


class _WithoutLogs(_Status, closed=True):
    logs_error: str


type Diagnosis = _WithLogs | _WithoutLogs
type LifecycleAction = Literal["start", "stop", "restart"]


class Submission(TypedDict, closed=True):
    number: int
    action: LifecycleAction
    waiting: Literal[True]


class ModUpdate(TypedDict, closed=True):
    restarted: bool
    verification_pending: bool


class _Port(TypedDict, closed=True):
    host: int
    container: int


class _Deployment(TypedDict, closed=True):
    image: str
    environment: dict[str, str]
    volume_idmap: str | None
    userns: str | None
    start_on_boot: bool
    ports: list[_Port]


class RoomDefinition(TypedDict, closed=True):
    """Redacted data returned by provision and the edit operation."""

    number: int
    template: str | None
    cluster: dict[str, object]
    deployment: _Deployment
    policy: _Policy


class StatusOperation(TypedDict, closed=True):
    operation: Literal["status"]
    game: NotRequired[bool]


class PublicInfoOperation(TypedDict, closed=True):
    operation: Literal["public_info"]
    address: NotRequired[str | None]


class DiagnoseOperation(TypedDict, closed=True):
    operation: Literal["diagnose"]


class _Lifecycle(TypedDict):
    operation: LifecycleAction
    timeout: NotRequired[float]


class LifecycleOperation(_Lifecycle, closed=True):
    wait: NotRequired[bool]


class _WaitOperation(_Lifecycle, closed=True):
    wait: NotRequired[Literal[True]]


class SubmitOperation(_Lifecycle, closed=True):
    wait: Literal[False]


class WaitReadyOperation(TypedDict, closed=True):
    operation: Literal["wait_ready"]
    timeout: NotRequired[float]


class GentlemanShutdownOperation(TypedDict, closed=True):
    operation: Literal["gentleman_shutdown"]
    message: NotRequired[str]
    interval: NotRequired[float]
    delay: NotRequired[float]


class Countdown(TypedDict, closed=True):
    template: str
    delay: NotRequired[float]
    interval: NotRequired[float]
    parameters: NotRequired[Mapping[str, str | int | float]]


class UpdateModsOperation(TypedDict, closed=True):
    operation: Literal["update_mods"]
    restart: NotRequired[bool]
    notice: NotRequired[Countdown | Mapping[str, object] | None]


class SetPolicyOperation(TypedDict, closed=True):
    operation: Literal["set_policy"]
    policy: PolicyInput


class EditOperation(TypedDict, closed=True):
    operation: Literal["edit"]
    changes: NotRequired[Sequence[tuple[str, object] | list[object]]]
    unset: NotRequired[Sequence[str]]


class _CallRequest(TypedDict, closed=True):
    method: str
    arguments: NotRequired[Mapping[str, object]]


class CallOperation(TypedDict, closed=True):
    operation: Literal["call"]
    request: _CallRequest


type StatusRequest = (
    StatusOperation | WaitReadyOperation | GentlemanShutdownOperation | _WaitOperation
)
type RemoteOperation = (
    StatusRequest
    | SubmitOperation
    | LifecycleOperation
    | PublicInfoOperation
    | UpdateModsOperation
    | SetPolicyOperation
    | CallOperation
)
type HostOperation = RemoteOperation | DiagnoseOperation | EditOperation
type HostRequest = HostOperation | Mapping[str, object]


class Permissions(TypedDict, closed=True):
    adminlist: list[str]
    blocklist: list[str]
    whitelist: list[str]


class VoteCommand(TypedDict, closed=True):
    command: str
    command_hash: int
    requires_target: bool
    options: list[str]
    timeout: int
    minimum_pass_count: int
    minimum_starter_age: float | None


class VoteOption(TypedDict, closed=True):
    description: str
    count: int


class Voter(TypedDict, closed=True):
    userid: str
    can_vote: bool
    selection: int | None


class Vote(TypedDict, closed=True):
    command: str
    command_hash: int
    starter_userid: str | None
    target_userid: str | None
    countdown: int
    options: list[VoteOption]
    voters: list[Voter]


class VoteStatus(TypedDict, closed=True):
    enabled: bool
    current: Vote | None

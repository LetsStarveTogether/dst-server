# Native timeouts include subprocess cleanup and slot acquisition.
# ruff: file-ignore[async-function-with-timeout]
"""Read a bounded window of managed room history from the local journal."""

from collections.abc import AsyncIterator, Iterator, Sequence
from dataclasses import asdict, dataclass, field
from datetime import datetime
from typing import Any, Literal, NamedTuple, Protocol, Self, TypedDict

from ._native import (
    DstError,
    decode_room_message,
    event_capture,
    event_userid_fields,
    normalize_event_filter,
)
from ._records import Failure, Record, error
from .events import GameEvent
from .logs import JournalRecord, _from_us, _utc

type Scalar = str | int | float | bool | None
type RejectionReason = Literal[
    "invalid_envelope",
    "invalid_identity",
    "invalid_gameplay",
    "invalid_coverage",
    "unsupported_schema",
]
type _Profile = Literal["off", "timeline", "play"]
type _TelemetryStatus = Literal["disabled", "active", "degraded", "failed"]
type _Capability = Literal["disabled", "active", "unsupported", "failed"]
type _Fault = Literal[
    "callback_failed",
    "encoding_failed",
    "event_too_large",
    "installation_failed",
    "queue_full",
    "schedule_failed",
    "write_failed",
]
type _HostIdKind = Literal["machine_id", "boot_id"]


def _failure(exc: Exception) -> dict[str, Any]:
    if isinstance(exc, DstError):
        return Failure(exc.code, exc.message, exc.details).to_dict()
    return Failure("internal", str(exc)).to_dict()


class LogTrace(TypedDict, closed=True):
    trace_id: str
    span_id: str
    trace_flags: int


class _LastError(TypedDict, closed=True):
    stage: str
    message: _Fault
    count: int
    revision: int


class _ShardLoss(TypedDict, closed=True):
    telemetry_gaps: int
    invalid_telemetry: int
    generation_rejected: int
    sequence_rejected: int
    reply_dropped: int
    relay_dropped: int


class _RoomLoss(TypedDict, closed=True):
    stdout_dropped: int


class CoverageBody(TypedDict, closed=True):
    requested_profile: _Profile
    profile: _Profile
    telemetry_status: _TelemetryStatus
    capabilities: dict[str, _Capability]
    faults: dict[str, _Fault]
    revision: int
    errors: int
    play_queue_dropped: int
    last_error: _LastError | None
    shard_loss: _ShardLoss
    room_loss: _RoomLoss


def _values(value: object, path: list[str]) -> Iterator[Scalar]:
    if not path:
        if value is None or isinstance(value, (str, int, float)):
            yield value
        return
    key = path[0].removesuffix("[]")
    if not isinstance(value, dict) or key not in value:
        return
    child = value[key]
    if key == path[0]:
        yield from _values(child, path[1:])
    elif isinstance(child, list):
        for item in child:
            yield from _values(item, path[1:])


def participants(event: GameEvent) -> Iterator[tuple[str, str]]:
    """Yield (body field, userid) for each observed role, including roster entries."""
    for role in event_userid_fields(event["event"]):
        for value in _values(event["data"], role.split(".")):
            if isinstance(value, str):
                yield role, value


@dataclass(frozen=True, slots=True)
class EventFilter(Record):
    """Match exact event names, shard names and a participant in any recorded role."""

    events: tuple[str, ...] = ()
    shards: tuple[str, ...] = ()
    userid: str | None = None

    def __post_init__(self) -> None:
        if self.events == () and self.shards == () and self.userid is None:
            return
        values = normalize_event_filter(asdict(self))
        object.__setattr__(self, "events", tuple(values["events"]))
        object.__setattr__(self, "shards", tuple(values["shards"]))

    @classmethod
    def resolve(cls, filter: Self | None) -> Self:
        if filter is None:
            return cls()
        if not isinstance(filter, cls):
            message = "filter must be an EventFilter or None"
            raise error(code="invalid", message=message)
        if type(filter) is cls:
            return filter
        return cls(filter.events, filter.shards, filter.userid)


@dataclass(frozen=True, slots=True)
class HistoryCheckpoint(Record):
    """Persist with the UID-based results of a page and return to the same reader."""

    scope: str
    cursor: str | None


@dataclass(frozen=True, slots=True)
class HistorySelection(Record):
    rooms: tuple[int, ...]
    since: datetime
    until: datetime
    namespace: str | None = None
    coverage_only: bool = False
    filter: EventFilter = field(default_factory=EventFilter)

    def __post_init__(self) -> None:
        if self.namespace is not None and (
            not isinstance(self.namespace, str)
            or not self.namespace.strip()
            or self.namespace.startswith("+")
            or any(c in self.namespace for c in "*\0\r\n")
        ):
            message = "history requires one journal namespace"
            raise error(code="invalid", message=message)
        object.__setattr__(self, "filter", EventFilter.resolve(self.filter))

    def to_native(self) -> dict[str, object]:
        value = asdict(self)
        value["since"] = _utc(self.since).isoformat()
        value["until"] = _utc(self.until).isoformat()
        return value


@dataclass(frozen=True, slots=True)
class _Observation(Record):
    uid: str
    unit: str
    cluster: str
    shard: str
    observed_timestamp_ns: int
    resource: dict[str, Any] = field(default_factory=dict, kw_only=True)
    attributes: dict[str, Any] = field(default_factory=dict, kw_only=True)
    severity_text: str | None = field(default=None, kw_only=True)
    trace: LogTrace | None = field(default=None, kw_only=True)
    receipt_time: datetime | None = field(default=None, kw_only=True)
    cursor: str | None = field(default=None, kw_only=True)


class ShardRun(NamedTuple):
    """Journal source within which the game's occurrence clocks can be compared."""

    unit: str
    cluster: str
    shard: str
    nonce: str
    generation: int


@dataclass(frozen=True, slots=True)
class HistoryRecord(_Observation):
    event: GameEvent

    @property
    def run(self) -> ShardRun:
        return ShardRun(
            self.unit,
            self.cluster,
            self.shard,
            self.event["nonce"],
            self.event["generation"],
        )

    def participants(self) -> Iterator[tuple[str, str]]:
        return participants(self.event)

    @staticmethod
    def from_journal(
        entry: JournalRecord, *, user: bool = False
    ) -> HistoryRecord | None:
        """Read one gameplay fact. Malformed observations raise DstError."""
        observation = observation_from_journal(entry, user=user)
        return observation if isinstance(observation, HistoryRecord) else None


@dataclass(frozen=True, slots=True)
class EventCapture(Record):
    """What one coverage sample says about the selected event's producer hooks."""

    profile: _Profile
    profile_includes_event: bool
    telemetry_status: _TelemetryStatus
    capabilities: dict[str, _Capability | Literal["unknown"]]


@dataclass(frozen=True, slots=True)
class CoverageChange(_Observation):
    """Capture settings and observer health reported by a shard's Agent."""

    nonce: str
    generation: int
    data: CoverageBody
    agent_instance_id: str

    def capture_for(self, name: str) -> EventCapture:
        """Read the installed hooks at this sample's time in this shard run."""
        minimum, hooks = event_capture(name)
        profile = self.data["profile"]
        return EventCapture(
            profile,
            profile == "play" or (profile == "timeline" and minimum == "timeline"),
            self.data["telemetry_status"],
            {hook: self.data["capabilities"].get(hook, "unknown") for hook in hooks},
        )

    @property
    def run(self) -> ShardRun:
        return ShardRun(
            self.unit, self.cluster, self.shard, self.nonce, self.generation
        )


def observation_from_journal(
    entry: JournalRecord, *, user: bool = False
) -> HistoryRecord | CoverageChange | None:
    """Read a gameplay or coverage observation from its emitting room unit."""
    unit = entry.emitting_unit(user=user)
    if unit is None:
        return None
    uid = entry.fields.get("_UID")
    raw = decode_room_message(
        entry.fields.get("MESSAGE"), unit, user, uid if isinstance(uid, str) else None
    )
    if raw is None:
        return None
    model = HistoryRecord if raw.pop("kind") == "gameplay" else CoverageChange
    return model(**raw, unit=unit, receipt_time=entry.timestamp, cursor=entry.cursor)


@dataclass(frozen=True, slots=True)
class HistoryRejection(Record):
    unit: str
    cursor: str
    receipt_time: datetime
    reason: RejectionReason


@dataclass(frozen=True, slots=True)
class HistoryReader(Record):
    """Host and credentials that selected the journal files for this page."""

    host_id: str
    host_id_kind: _HostIdKind
    effective_uid: int
    effective_gid: int
    groups: tuple[int, ...]
    executable: str


@dataclass(frozen=True, slots=True)
class HistoryPage(Record):
    """Observations retain native order, including interleaved coverage changes."""

    observations: tuple[HistoryRecord | CoverageChange, ...]
    rejections: tuple[HistoryRejection, ...]
    visible_units: tuple[str, ...]
    reader: HistoryReader
    selection: HistorySelection
    user: bool
    candidates_read: int
    checkpoint: HistoryCheckpoint
    has_more: bool
    diagnostics: str
    diagnostics_truncated: bool
    after: str | None = None

    @classmethod
    def from_native(cls, raw: dict[str, Any]) -> Self:
        selection = raw["selection"].copy()
        return cls.from_dict(
            raw
            | {
                "user": selection.pop("user"),
                "selection": selection,
                "observations": [_native_row(row) for row in raw["observations"]],
                "rejections": [_native_row(row) for row in raw["rejections"]],
            }
        )

    @property
    def records(self) -> tuple[HistoryRecord, ...]:
        return tuple(row for row in self.observations if isinstance(row, HistoryRecord))

    @property
    def coverage(self) -> tuple[CoverageChange, ...]:
        return tuple(
            row for row in self.observations if isinstance(row, CoverageChange)
        )

    @property
    def rejected(self) -> int:
        return len(self.rejections)


def _native_row(row: dict[str, Any], **position: Any) -> dict[str, Any]:
    fields = row | position
    fields.pop("kind", None)
    if "receipt_timestamp_us" in fields:
        fields["receipt_time"] = _from_us(fields.pop("receipt_timestamp_us"))
    return fields


class HistorySource(Protocol):
    """Read history pages from a Host or another source with the same contract."""

    async def read_history(
        self,
        selection: HistorySelection,
        *,
        page_size: int | None = None,
        checkpoint: HistoryCheckpoint | None = None,
        timeout: float | None = None,
    ) -> HistoryPage: ...


async def read_history(
    host: HistorySource,
    numbers: Sequence[int],
    *,
    since: datetime,
    until: datetime,
    checkpoint: HistoryCheckpoint | None = None,
    timeout: float | None = None,
    page_size: int | None = None,
    coverage_only: bool = False,
    filter: EventFilter | None = None,
    namespace: str | None = None,
) -> AsyncIterator[HistoryPage]:
    """Scan a half-open receipt window, resuming from a matching checkpoint."""
    selection = HistorySelection(
        tuple(numbers),
        since,
        until,
        namespace,
        coverage_only,
        EventFilter.resolve(filter),
    )
    seen: set[str] = set()
    while True:
        previous = checkpoint.cursor if checkpoint is not None else None
        if previous:
            seen.add(previous)
        page = await host.read_history(
            selection, page_size=page_size, checkpoint=checkpoint, timeout=timeout
        )
        if checkpoint is not None and checkpoint.scope != page.checkpoint.scope:
            raise error(
                code="invalid", message="history source changed during pagination"
            )
        if page.candidates_read == 0:
            valid = not page.has_more and page.checkpoint.cursor == previous
        else:
            valid = (
                page.candidates_read > 0
                and isinstance(page.checkpoint.cursor, str)
                and bool(page.checkpoint.cursor)
                and page.checkpoint.cursor not in seen
            )
        if not valid:
            message = "history cursor did not match progress"
            raise error(code="invalid", message=message)
        yield page
        if not page.has_more:
            return
        checkpoint = page.checkpoint

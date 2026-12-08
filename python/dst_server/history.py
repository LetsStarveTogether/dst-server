"""Read a bounded window of managed room history from the local journal."""

from collections import Counter
from collections.abc import AsyncIterator, Iterable, Iterator, MutableSet, Sequence
from dataclasses import asdict, dataclass, field
from datetime import datetime
from typing import Any, Literal, NamedTuple, Protocol, Self, TypedDict

from ._native import (
    decode_room_message,
    event_capture,
    event_userid_fields,
    normalize_event_filter,
)
from .events import GameEvent
from .logs import JournalRecord, _from_us, _utc

__all__ = [
    "CoverageBody",
    "CoverageChange",
    "EventCapture",
    "EventFilter",
    "HistoryCheckpoint",
    "HistoryPage",
    "HistoryReader",
    "HistoryRecord",
    "HistoryRejection",
    "HistorySelection",
    "HistorySource",
    "LogTrace",
    "RejectionReason",
    "ShardRun",
    "count_by",
    "observation_from_journal",
    "participants",
    "read_history",
    "replay_by_run",
]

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


class _NativeFilter(TypedDict, closed=True):
    events: list[str]
    shards: list[str]
    userid: str | None


class _NativeSelection(TypedDict, closed=True):
    rooms: list[int]
    since: str
    until: str
    user: bool
    namespace: str | None
    coverage_only: bool
    where: _NativeFilter


class _NativeReader(TypedDict, closed=True):
    host_id: str
    host_id_kind: _HostIdKind
    effective_uid: int
    effective_gid: int
    groups: list[int]
    executable: str


class _NativeCheckpoint(TypedDict, closed=True):
    scope: str
    cursor: str | None


class _ObservationFields(TypedDict):
    uid: str
    cluster: str
    shard: str
    observed_timestamp_ns: int
    resource: dict[str, Any]
    attributes: dict[str, Any]
    severity_text: str | None
    trace: LogTrace | None


class _Gameplay(_ObservationFields):
    kind: Literal["gameplay"]
    event: GameEvent


class _Coverage(_ObservationFields):
    kind: Literal["coverage"]
    nonce: str
    generation: int
    data: CoverageBody
    agent_instance_id: str


class _NativeGameplay(_Gameplay, closed=True):
    pass


class _NativeCoverage(_Coverage, closed=True):
    pass


type _NativeObservation = _NativeGameplay | _NativeCoverage


class _JournalPosition(TypedDict):
    unit: str
    cursor: str
    receipt_timestamp_us: int


class _JournalGameplay(_Gameplay, _JournalPosition, closed=True):
    pass


class _JournalCoverage(_Coverage, _JournalPosition, closed=True):
    pass


type _JournalObservation = _JournalGameplay | _JournalCoverage


class _JournalRejection(_JournalPosition, closed=True):
    reason: RejectionReason


class _NativePage(TypedDict, closed=True):
    reader: _NativeReader
    selection: _NativeSelection
    observations: list[_JournalObservation]
    rejections: list[_JournalRejection]
    visible_units: list[str]
    candidates_read: int
    next_cursor: str | None
    checkpoint: _NativeCheckpoint
    has_more: bool
    diagnostics: str
    diagnostics_truncated: bool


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
class EventFilter:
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
    def resolve(cls, where: Self | None) -> Self:
        if where is None:
            return cls()
        if not isinstance(where, cls):
            message = "where must be an EventFilter or None"
            raise TypeError(message)
        if type(where) is cls:
            return where
        return cls(where.events, where.shards, where.userid)


@dataclass(frozen=True, slots=True)
class HistoryCheckpoint:
    """Persist with the UID-based results of a page and return to the same reader."""

    scope: str
    cursor: str | None


@dataclass(frozen=True, slots=True)
class HistorySelection:
    rooms: tuple[int, ...]
    since: datetime
    until: datetime
    namespace: str | None = None
    coverage_only: bool = False
    where: EventFilter = field(default_factory=EventFilter)

    def to_native(self) -> dict[str, object]:
        value = asdict(self)
        value["since"] = _utc(self.since).isoformat()
        value["until"] = _utc(self.until).isoformat()
        return value


@dataclass(frozen=True, slots=True)
class _Observation:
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
        """Read one gameplay fact. Malformed observations raise ValueError."""
        observation = observation_from_journal(entry, user=user)
        return observation if isinstance(observation, HistoryRecord) else None


@dataclass(frozen=True, slots=True)
class EventCapture:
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
    return _observation(raw, unit, entry.timestamp, entry.cursor) if raw else None


def replay_by_run(
    records: Iterable[HistoryRecord],
) -> dict[ShardRun, list[HistoryRecord]]:
    """Group a bounded selection of records by run and sort each run by game time.

    Pass records from every page in the selection. The first observation of each
    UID is replayed. A tie on both game clocks retains send order.
    The order of occurrence within that tie is unknown.
    Clocks from different runs are independent.

    Returns:
        Records for each run in occurrence order, with runs in first-seen order.
    """
    by_uid: dict[str, HistoryRecord] = {}
    for record in records:
        by_uid.setdefault(record.uid, record)
    runs: dict[ShardRun, list[HistoryRecord]] = {}
    for record in by_uid.values():
        runs.setdefault(record.run, []).append(record)
    for rows in runs.values():
        rows.sort(
            key=lambda row: (
                row.event["tick"],
                row.event["monotonic_ms"],
                row.event["seq"],
            )
        )
    return runs


@dataclass(frozen=True, slots=True)
class HistoryRejection:
    unit: str
    cursor: str
    receipt_time: datetime
    reason: RejectionReason


@dataclass(frozen=True, slots=True)
class HistoryReader:
    """Host and credentials that selected the journal files for this page."""

    host_id: str
    host_id_kind: _HostIdKind
    effective_uid: int
    effective_gid: int
    groups: tuple[int, ...]
    executable: str


@dataclass(frozen=True, slots=True)
class HistoryPage:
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

    @classmethod
    def from_native(cls, raw: _NativePage) -> Self:
        reader = raw["reader"]
        selection = raw["selection"]
        where = selection["where"]
        return cls(
            observations=tuple(
                _observation(
                    row,
                    row["unit"],
                    _from_us(row["receipt_timestamp_us"]),
                    row["cursor"],
                )
                for row in raw["observations"]
            ),
            rejections=tuple(
                HistoryRejection(
                    row["unit"],
                    row["cursor"],
                    _from_us(row["receipt_timestamp_us"]),
                    row["reason"],
                )
                for row in raw["rejections"]
            ),
            visible_units=tuple(raw["visible_units"]),
            reader=HistoryReader(
                reader["host_id"],
                reader["host_id_kind"],
                reader["effective_uid"],
                reader["effective_gid"],
                tuple(reader["groups"]),
                reader["executable"],
            ),
            selection=HistorySelection(
                tuple(selection["rooms"]),
                datetime.fromisoformat(selection["since"]),
                datetime.fromisoformat(selection["until"]),
                selection["namespace"],
                selection["coverage_only"],
                EventFilter(
                    tuple(where["events"]), tuple(where["shards"]), where["userid"]
                ),
            ),
            user=selection["user"],
            candidates_read=raw["candidates_read"],
            checkpoint=HistoryCheckpoint(**raw["checkpoint"]),
            has_more=raw["has_more"],
            diagnostics=raw["diagnostics"],
            diagnostics_truncated=raw["diagnostics_truncated"],
        )

    @property
    def next_cursor(self) -> str | None:
        return self.checkpoint.cursor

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


class _ObservationArgs(_ObservationFields, closed=True):
    unit: str
    receipt_time: datetime | None
    cursor: str | None


def _observation(
    raw: _NativeObservation | _JournalObservation,
    unit: str,
    receipt: datetime | None = None,
    cursor: str | None = None,
) -> HistoryRecord | CoverageChange:
    fields: _ObservationArgs = {
        "uid": raw["uid"],
        "unit": unit,
        "cluster": raw["cluster"],
        "shard": raw["shard"],
        "observed_timestamp_ns": raw["observed_timestamp_ns"],
        "resource": raw["resource"],
        "attributes": raw["attributes"],
        "severity_text": raw["severity_text"],
        "trace": raw["trace"],
        "receipt_time": receipt,
        "cursor": cursor,
    }
    if raw["kind"] == "coverage":
        return CoverageChange(
            **fields,
            nonce=raw["nonce"],
            generation=raw["generation"],
            data=raw["data"],
            agent_instance_id=raw["agent_instance_id"],
        )
    return HistoryRecord(**fields, event=raw["event"])


class HistorySource(Protocol):
    """Read history pages from a Host or another source with the same contract."""

    async def history_page(
        self,
        selection: HistorySelection,
        *,
        page_size: int = 500,
        cursor: str | None = None,
        checkpoint: HistoryCheckpoint | None = None,
    ) -> HistoryPage: ...


async def read_history(
    host: HistorySource,
    numbers: Sequence[int],
    *,
    since: datetime,
    until: datetime,
    cursor: str | None = None,
    checkpoint: HistoryCheckpoint | None = None,
    page_size: int = 500,
    coverage_only: bool = False,
    where: EventFilter | None = None,
    namespace: str | None = None,
) -> AsyncIterator[HistoryPage]:
    """Scan a half-open receipt window in native journal order.

    Supply a saved checkpoint to validate the source and selection before resuming.
    For a durable aggregate, commit the checkpoint and distinct UIDs together.
    Yields:
        Pages with ordered observations, rejections and resumable progress.

    Raises:
        ValueError: A page's cursor does not match its progress through candidates.
    """
    where = EventFilter.resolve(where)
    selection = HistorySelection(
        tuple(numbers), since, until, namespace, coverage_only, where
    )
    seen: set[str] = set()
    while True:
        previous = checkpoint.cursor if checkpoint is not None else cursor
        if previous:
            seen.add(previous)
        page = await host.history_page(
            selection, page_size=page_size, cursor=cursor, checkpoint=checkpoint
        )
        if page.candidates_read == 0:
            valid = not page.has_more and page.next_cursor == previous
        else:
            valid = (
                page.candidates_read > 0
                and isinstance(page.next_cursor, str)
                and bool(page.next_cursor)
                and page.next_cursor not in seen
            )
        if not valid:
            message = "history cursor did not match progress"
            raise ValueError(message)
        yield page
        if not page.has_more:
            return
        cursor, checkpoint = None, page.checkpoint


def count_by(
    records: Iterable[HistoryRecord],
    *,
    field: str,
    event: str | None = None,
    seen: MutableSet[str] | None = None,
) -> list[tuple[Scalar, int]]:
    """Count distinct UIDs by a GameEvent field, e.g. cycle or data.players[].userid.

    Pass the same seen set across pages and resumed reads of one aggregation.
    Each call adds new UIDs for the selected event to seen after iteration succeeds.

    Returns:
        (value, count) pairs in first observation order. Missing fields have no group.
        An explicit JSON null forms its own group. False and zero stay separate.

    Raises:
        ValueError: The GameEvent field path is malformed.
    """
    path = field.split(".")
    if not all(key.removesuffix("[]").isidentifier() for key in path):
        message = "use a dotted GameEvent field with [] for array elements"
        raise ValueError(message)
    pending: set[str] = set()
    counts: Counter[tuple[type, Scalar]] = Counter()
    for record in records:
        if event is not None and record.event["event"] != event:
            continue
        if record.uid in pending or (seen is not None and record.uid in seen):
            continue
        pending.add(record.uid)
        groups = ((type(value), value) for value in _values(record.event, path))
        counts.update(dict.fromkeys(groups, 1))
    if seen is not None:
        seen |= pending
    return [(value, count) for (_, value), count in counts.items()]

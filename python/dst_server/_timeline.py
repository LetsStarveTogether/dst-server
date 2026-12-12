"""Reconcile bounded room histories by Agent observation time and producer UID."""

from collections import Counter, defaultdict
from collections.abc import Iterable, Iterator, Sequence
from dataclasses import dataclass, field, fields, replace
from datetime import UTC, datetime, timedelta
from itertools import chain
from math import isfinite
from typing import Any, Literal, get_args

from ._history import (
    CoverageChange,
    EventFilter,
    HistoryPage,
    HistoryRecord,
    HistorySelection,
    HistorySource,
    Scalar,
    ShardRun,
    _failure,
    _values,
    read_history,
)
from ._live_history import LiveHistoryBatch
from ._native import (
    DEFAULT_HISTORY_PAGE_SIZE,
    NETDATA_LIMIT,
    event_userid_fields,
    reconcile_history,
    validate_coverage,
    validate_event,
)
from ._records import Record, error
from ._telemetry_history import RoomStream, TelemetryHistory, TelemetryHit
from .events import event_names
from .identity import RoomId, validate_node
from .logs import NetdataLogs, _utc
lazy from .management import LocalHost, RemoteHost

type Page = HistoryPage | TelemetryHistory | LiveHistoryBatch
type _Record = HistoryRecord | CoverageChange
type _GroupValue = RoomId | tuple[RoomId, ShardRun] | str | int | None
Dimension = Literal[
    "room", "cluster", "shard", "run", "session_id", "generation", "event"
]
_COVERAGE = "dst.telemetry.coverage"
_EVENTS = frozenset(event_names())


@dataclass(frozen=True, slots=True)
class Occurrence(Record):
    """One delivery, with its original page, receipt or stream and diagnostics."""

    page: Page = field(repr=False)
    row: _Record | TelemetryHit

    @property
    def source(self) -> Literal["journal", "netdata", "live"]:
        if isinstance(self.page, HistoryPage):
            return "journal"
        return "netdata" if isinstance(self.page, TelemetryHistory) else "live"

    @property
    def observed_timestamp_ns(self) -> int:
        if isinstance(self.row, TelemetryHit):
            return self.row.timestamp_ns
        return self.row.observed_timestamp_ns

    def to_dict(self) -> dict[str, Any]:
        """The timeline serializes each source page once, independently of its rows."""
        return {"source": self.source, "row": self.row.to_dict()}


@dataclass(frozen=True, slots=True)
class TimelineEntry(Record):
    """Prefer a journal receipt for matching copies. Conflicts have no chosen record."""

    room_id: RoomId
    uid: str
    observed_timestamp_ns: int
    occurrences: tuple[Occurrence, ...]
    conflict: bool
    record: _Record | None

    @property
    def sources(self) -> frozenset[str]:
        return frozenset(item.source for item in self.occurrences)


@dataclass(frozen=True, slots=True)
class HistoryFailure(Record):
    """A source call that raised. Returned pages retain their own read errors."""

    node: str
    source: HistorySelection | RoomStream
    error: Exception

    def to_dict(self) -> dict[str, Any]:
        return Record.to_dict(self) | {"error": _failure(self.error)}


@dataclass(slots=True)
class PlayerActivity(Record):
    """Observed participation, including roster entries and passive roles."""

    first_observed_ns: int
    last_observed_ns: int
    events: Counter[str] = field(default_factory=Counter)
    roles: Counter[tuple[str, str]] = field(default_factory=Counter)

    def to_dict(self) -> dict[str, Any]:
        roles = [
            {"event": event, "role": role, "count": count}
            for (event, role), count in self.roles.items()
        ]
        return Record.to_dict(self) | {"roles": roles}


@dataclass(frozen=True, slots=True)
class Timeline(Record):
    """Entries use [since_ns, until_ns). Source pages retain their original bounds."""

    since_ns: int
    until_ns: int
    entries: tuple[TimelineEntry, ...]
    pages: tuple[tuple[str, Page], ...] = field(repr=False)
    failures: tuple[HistoryFailure, ...] = ()

    def to_dict(self) -> dict[str, Any]:
        return Record.to_dict(self) | {"incomplete": self.incomplete}

    @property
    def incomplete(self) -> bool:
        """Flag known read gaps and conflicts. Capture and retention remain unknown."""
        if (
            self.failures
            or not self.pages
            or any(item.conflict for item in self.entries)
        ):
            return True
        pending = set()
        resumed = set()
        for node, page in self.pages:
            if isinstance(page, HistoryPage):
                scope = page.checkpoint.scope
                resumed.add((node, scope, page.after))
                if page.has_more:
                    pending.add((node, scope, page.checkpoint.cursor))
                if page.rejections or page.diagnostics or page.diagnostics_truncated:
                    return True
            elif isinstance(page, TelemetryHistory):
                if any(
                    part.error is not None
                    or part.truncated is not False
                    or part.unverified
                    or part.diagnostics_truncated
                    or part.file_status not in {"observed", "files_found"}
                    for part in (page.gameplay, page.coverage)
                ):
                    return True
            elif page.dropped != 0 or page.rejections or page.error is not None:
                return True
        return not pending <= resumed

    def gameplay(self) -> Iterator[tuple[RoomId, HistoryRecord]]:
        """Yield one unambiguous full gameplay observation per room and UID."""
        for item in self.entries:
            if isinstance(item.record, HistoryRecord):
                yield item.room_id, item.record

    @property
    def projected_only(self) -> tuple[TimelineEntry, ...]:
        return tuple(
            item for item in self.entries if item.record is None and not item.conflict
        )

    def replay_by_run(self) -> dict[tuple[RoomId, ShardRun], list[HistoryRecord]]:
        """Order complete events by game clocks within the same room and shard run."""
        runs: dict[tuple[RoomId, ShardRun], list[HistoryRecord]] = {}
        for room, row in self.gameplay():
            runs.setdefault((room, row.run), []).append(row)
        for records in runs.values():
            records.sort(
                key=lambda row: (
                    row.event["tick"],
                    row.event["monotonic_ms"],
                    row.event["seq"],
                )
            )
        return runs

    def count_by(
        self, *, field: str, event: str | None = None
    ) -> list[tuple[Scalar, int]]:
        """Count each scalar once per event, keeping False and zero distinct."""
        path = field.split(".")
        if not all(key.removesuffix("[]").isidentifier() for key in path):
            raise error(
                code="invalid",
                message="use a dotted GameEvent field with [] for array elements",
            )
        counts: Counter[tuple[type, Scalar]] = Counter()
        for _, row in self.gameplay():
            if event is not None and row.event["event"] != event:
                continue
            groups = ((type(value), value) for value in _values(row.event, path))
            counts.update(dict.fromkeys(groups, 1))
        return [(value, count) for (_, value), count in counts.items()]

    def counts(self, *by: Dimension) -> Counter[tuple[_GroupValue, ...]]:
        """Group full gameplay by event by default. A run includes its RoomId."""
        by = by or ("event",)
        if not set(by).issubset(get_args(Dimension)):
            message = f"expected timeline dimensions from {get_args(Dimension)}"
            raise error(code="invalid", message=message)
        counts = Counter()
        for room, row in self.gameplay():
            values = {
                "room": room,
                "cluster": row.cluster,
                "shard": row.shard,
                "run": (room, row.run),
                "session_id": row.event["session_id"],
                "generation": row.event["generation"],
                "event": row.event["event"],
            }
            counts[tuple(values[key] for key in by)] += 1
        return counts

    def player_activity(self) -> dict[tuple[RoomId, str], PlayerActivity]:
        """Count each participant once per event and once per distinct schema role."""
        activity: dict[tuple[RoomId, str], PlayerActivity] = {}
        for room, row in self.gameplay():
            when = row.observed_timestamp_ns
            event = row.event["event"]
            seen: set[str] = set()
            for role, userid in dict.fromkeys(row.participants()):
                key = room, userid
                if key not in activity:
                    activity[key] = PlayerActivity(when, when)
                player = activity[key]
                player.roles[event, role] += 1
                if userid not in seen:
                    player.events[event] += 1
                    player.last_observed_ns = when
                    seen.add(userid)
        return activity

    def public_summary(self) -> dict[str, int | bool]:
        """Only fixed names and counts leave the private observation set."""
        return {
            "gameplay": sum(isinstance(e.record, HistoryRecord) for e in self.entries),
            "coverage": sum(isinstance(e.record, CoverageChange) for e in self.entries),
            "projected_only": len(self.projected_only),
            "conflicts": sum(e.conflict for e in self.entries),
            "incomplete": self.incomplete,
        }


def _occurrences(node: str, page: Page) -> Iterator[tuple[RoomId, Occurrence]]:
    validate_node(node)
    if isinstance(page, TelemetryHistory):
        room = RoomId(node, page.source.number)
        for hit in chain(page.gameplay.hits, page.coverage.hits):
            yield room, Occurrence(page, hit)
        return
    rooms = page.selection.rooms if isinstance(page, HistoryPage) else (page.number,)
    units = {f"dst-{number:03}.service": RoomId(node, number) for number in rooms}
    for row in page.observations:
        if row.unit not in units:
            message = "observation unit does not belong to its selected rooms"
            raise error(code="invalid", message=message)
        yield units[row.unit], Occurrence(page, row)


def _entry(
    room: RoomId, uid: str, when: int, copies: list[Occurrence]
) -> TimelineEntry:
    full = None
    records = []
    projections = []
    for item in copies:
        row = item.row
        if isinstance(row, TelemetryHit):
            if len(copies) > 1 and isinstance(item.page, TelemetryHistory):
                projections.append((item.page.source.to_dict(), row.to_dict()))
            continue
        if full is None or (full.cursor is None and row.cursor is not None):
            full = row
        if len(copies) > 1:
            records.append({
                f.name: getattr(row, f.name)
                for f in fields(row)
                if f.name not in {"cursor", "receipt_time", "unit"}
            })
    conflict = len(copies) > 1 and reconcile_history(records, projections)
    return TimelineEntry(
        room, uid, when, tuple(copies), conflict, None if conflict else full
    )


def merge_history(
    pages: Iterable[tuple[str, Page]],
    *,
    since_ns: int,
    until_ns: int,
    failures: Iterable[HistoryFailure] = (),
) -> Timeline:
    """Merge (node, page) pairs by room and UID in Agent observation order."""
    if (
        type(since_ns) is not int
        or type(until_ns) is not int
        or not 0 <= since_ns < until_ns
    ):
        message = "require a positive observation window in integer Unix nanoseconds"
        raise error(code="invalid", message=message)
    pages = tuple(pages)
    groups: dict[tuple[RoomId, str], list[Occurrence]] = defaultdict(list)
    for node, page in pages:
        for room, item in _occurrences(node, page):
            groups[room, item.row.uid].append(item)
    entries = []
    for (room, uid), copies in groups.items():
        times = (item.observed_timestamp_ns for item in copies)
        when = min((t for t in times if since_ns <= t < until_ns), default=None)
        if when is not None:
            entries.append(_entry(room, uid, when, copies))
    entries.sort(key=lambda e: (e.observed_timestamp_ns, e.room_id, e.uid))
    return Timeline(since_ns, until_ns, tuple(entries), pages, tuple(failures))


def _unix_ns(value: datetime) -> int:
    elapsed = _utc(value) - datetime(1970, 1, 1, tzinfo=UTC)
    return (elapsed // timedelta(microseconds=1)) * 1000


def _selected_rooms(
    host: HistorySource,
    node: str,
    numbers: Sequence[int],
    netdata: NetdataLogs | None,
    streams: Sequence[RoomStream],
) -> tuple[int, ...]:
    if isinstance(host, RemoteHost) and host.node != node:
        message = "remote host does not match the requested node"
        raise error(code="invalid", message=message)
    rooms = tuple(RoomId(node, number).number for number in numbers)
    if not rooms or any(RoomId(node, s.number).number not in rooms for s in streams):
        message = "select rooms including every requested Netdata stream"
        raise error(code="invalid", message=message)
    if bool(streams) != (netdata is not None):
        message = "supply both netdata and its known room streams"
        raise error(code="invalid", message=message)
    return rooms


def _valid_row(row: _Record) -> bool:
    if isinstance(row, HistoryRecord):
        validate_event(row.event)
    else:
        validate_coverage(row.data)
    return (
        isinstance(row.uid, str)
        and bool(row.uid)
        and isinstance(row.shard, str)
        and type(row.observed_timestamp_ns) is int
        and row.observed_timestamp_ns >= 0
        and isinstance(row.attributes, dict)
        and isinstance(row.resource, dict)
        and isinstance(row.cluster, str)
    )


def _matches(row: _Record | TelemetryHit, filter: EventFilter) -> bool:
    if filter.shards and row.shard not in filter.shards:
        return False
    if isinstance(row, CoverageChange):
        return True
    name = row.event_name if isinstance(row, TelemetryHit) else row.event["event"]
    if name == _COVERAGE:
        return isinstance(row, TelemetryHit)
    if name not in (filter.events or _EVENTS):
        return False
    if filter.userid is None:
        return True
    if isinstance(row, HistoryRecord):
        return any(user == filter.userid for _, user in row.participants())
    for role in event_userid_fields(name):
        ids = row.values(f"body.{role}")
        if filter.userid in ids and ("[]" in role or len(set(ids)) == 1):
            return True
    return False


def _check_journal(
    host: HistorySource,
    page: HistoryPage,
    expected: HistorySelection,
    page_size: int,
    previous: HistoryPage | None,
) -> None:
    if type(host) in {LocalHost, RemoteHost}:
        return
    actual = page.selection
    rows = len(page.observations) + len(page.rejections)
    if (
        any(type(room) is not int for room in actual.rooms)
        or set(actual.rooms) != set(expected.rooms)
        or replace(actual, rooms=expected.rooms) != expected
        or not isinstance(page.checkpoint.scope, str)
        or not rows <= page.candidates_read <= page_size
    ):
        message = "journal page does not match the requested selection or limit"
        raise error(code="invalid", message=message)
    if previous is not None and (
        page.reader != previous.reader
        or page.user != previous.user
        or page.checkpoint.scope != previous.checkpoint.scope
    ):
        message = "journal source changed during pagination"
        raise error(code="invalid", message=message)
    units = {f"dst-{number:03}.service" for number in expected.rooms}
    visible = set(page.visible_units)
    if (
        len(visible) != len(page.visible_units)
        or len(visible) > page.candidates_read
        or not visible <= units
        or any(
            row.unit not in visible
            or row.receipt_time is None
            or not expected.since <= row.receipt_time < expected.until
            for row in chain(page.observations, page.rejections)
        )
        or any(
            not _valid_row(row) or not _matches(row, expected.filter)
            for row in page.observations
        )
    ):
        message = "invalid journal row or row outside the requested selection"
        raise error(code="invalid", message=message)


def _check_telemetry(
    result: TelemetryHistory,
    source: RoomStream,
    filter: EventFilter,
    start: int,
    end: int,
    limit: int,
) -> None:
    if (
        type(result.source.number) is not int
        or result.source != source
        or result.filter != filter
        or result.fields
        or result.limit != limit
    ):
        message = "Netdata result does not match the requested stream, filter or limit"
        raise error(code="invalid", message=message)
    second = 10**9
    if (
        _unix_ns(result.since) != start
        or _unix_ns(result.until) != end
        or _unix_ns(result.native_since) != start // second * second
        or _unix_ns(result.native_until) != (end + second - 1) // second * second
    ):
        message = "Netdata search returned a different time window"
        raise error(code="invalid", message=message)
    for page, coverage in ((result.gameplay, False), (result.coverage, True)):
        if not len(page.hits) <= page.returned_candidates <= limit:
            message = "Netdata page exceeds its candidate budget"
            raise error(code="invalid", message=message)
        for hit in page.hits:
            if (
                not hit.uid
                or reconcile_history([], [(source.to_dict(), hit.to_dict())])
                or (hit.event_name == _COVERAGE) != coverage
                or not start <= hit.timestamp_ns < end
                or not _matches(hit, filter)
            ):
                message = "Netdata row does not match the requested stream or selection"
                raise error(code="invalid", message=message)


def _page_size(host: HistorySource, page_size: int | None) -> int:
    if page_size is None:
        page_size = getattr(host, "history_page_size", None)
    return DEFAULT_HISTORY_PAGE_SIZE if page_size is None else page_size


def _validate_limits(
    page_size: int, max_pages: int, limit: int, timeout: float | None
) -> None:
    if any(type(n) is not int or n < 1 for n in (page_size, max_pages, limit)):
        message = "page_size, max_pages and limit must be positive integers"
        raise error(code="invalid", message=message)
    if timeout is not None and (
        type(timeout) not in {float, int} or timeout <= 0 or not isfinite(timeout)
    ):
        message = "timeout must be positive and finite"
        raise error(code="invalid", message=message)


async def read_timeline(
    host: HistorySource,
    node: str,
    numbers: Sequence[int],
    *,
    since: datetime,
    until: datetime,
    filter: EventFilter | None = None,
    receipt_since: datetime | None = None,
    receipt_until: datetime | None = None,
    namespace: str | None = None,
    page_size: int | None = None,
    max_pages: int = 10,
    timeout: float | None = None,  # ruff: ignore[async-function-with-timeout]
    netdata: NetdataLogs | None = None,
    streams: Sequence[RoomStream] = (),
    limit: int = NETDATA_LIMIT,
) -> Timeline:
    """Read a bounded window, applying timeout to each journal page or stream query."""
    selected = EventFilter.resolve(filter)
    streams = tuple(streams)
    rooms = _selected_rooms(host, node, numbers, netdata, streams)
    page_size = _page_size(host, page_size)
    _validate_limits(page_size, max_pages, limit, timeout)
    start, end = _unix_ns(since), _unix_ns(until)
    lower = _utc(since if receipt_since is None else receipt_since)
    upper = _utc(until if receipt_until is None else receipt_until)
    if not 0 <= start < end or not 0 <= _unix_ns(lower) < _unix_ns(upper):
        message = "require positive observation and receipt windows"
        raise error(code="invalid", message=message)
    pages: list[tuple[str, Page]] = []
    failures = []
    selection = HistorySelection(rooms, lower, upper, namespace, filter=selected)
    previous = None
    try:
        async for page in read_history(
            host,
            rooms,
            since=lower,
            until=upper,
            namespace=namespace,
            filter=selected,
            page_size=page_size,
            timeout=timeout,
        ):
            _check_journal(host, page, selection, page_size, previous)
            pages.append((node, page))
            previous = page
            if len(pages) >= max_pages:
                break
    except Exception as failure:
        failures.append(HistoryFailure(node, selection, failure.with_traceback(None)))
    if netdata is not None:
        for source in dict.fromkeys(streams):
            try:
                result = await netdata.search(
                    source,
                    since=since,
                    until=until,
                    filter=selected,
                    limit=limit,
                    timeout=timeout,
                )
                if type(netdata) is not NetdataLogs:
                    _check_telemetry(result, source, selected, start, end, limit)
            except Exception as failure:
                failures.append(
                    HistoryFailure(node, source, failure.with_traceback(None))
                )
            else:
                pages.append((node, result))
    return merge_history(pages, since_ns=start, until_ns=end, failures=failures)

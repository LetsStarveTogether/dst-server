"""Reconcile bounded room histories by Agent observation time and producer UID."""

from collections import Counter, defaultdict
from collections.abc import Iterable, Iterator, Sequence
from dataclasses import dataclass, field, fields, replace
from datetime import UTC, datetime, timedelta
from itertools import chain
from typing import Literal, get_args

from ._native import event_userid_fields
from .events import event_names
from .history import (
    CoverageChange,
    EventFilter,
    HistoryPage,
    HistoryRecord,
    HistorySelection,
    HistorySource,
    ShardRun,
    _values,
    read_history,
)
from .identity import RoomId, validate_node
from .live_history import LiveHistoryBatch
from .logs import NetdataLogs, _utc
from .remote import RemoteHost
from .telemetry_history import RoomStream, TelemetryHistory, TelemetryHit

type Page = HistoryPage | TelemetryHistory | LiveHistoryBatch
type _Record = HistoryRecord | CoverageChange
type _GroupValue = RoomId | tuple[RoomId, ShardRun] | str | int | None
Dimension = Literal[
    "room", "cluster", "shard", "run", "session_id", "generation", "event"
]
_COVERAGE = "dst.telemetry.coverage"
_EVENTS = frozenset(event_names())


@dataclass(frozen=True, slots=True)
class Occurrence:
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


@dataclass(frozen=True, slots=True)
class TimelineEntry:
    """Prefer a journal receipt for matching copies. Conflicts have no chosen record."""

    room: RoomId
    uid: str
    observed_timestamp_ns: int
    occurrences: tuple[Occurrence, ...]
    conflict: bool
    record: _Record | None

    @property
    def sources(self) -> frozenset[str]:
        return frozenset(item.source for item in self.occurrences)


@dataclass(frozen=True, slots=True)
class HistoryFailure:
    """A source call that raised. Returned pages retain their own read errors."""

    node: str
    source: HistorySelection | RoomStream
    error: Exception


@dataclass(slots=True)
class PlayerActivity:
    """Observed participation, including roster entries and passive roles."""

    first_observed_ns: int
    last_observed_ns: int
    events: Counter[str] = field(default_factory=Counter)
    roles: Counter[tuple[str, str]] = field(default_factory=Counter)


@dataclass(frozen=True, slots=True)
class Timeline:
    """Entries use [since_ns, until_ns). Source pages retain their original bounds."""

    since_ns: int
    until_ns: int
    entries: tuple[TimelineEntry, ...]
    pages: tuple[tuple[str, Page], ...] = field(repr=False)
    failures: tuple[HistoryFailure, ...] = ()

    @property
    def incomplete(self) -> bool:
        """Flag known read gaps and conflicts. Capture and retention remain unknown."""
        if (
            self.failures
            or not self.pages
            or any(item.conflict for item in self.entries)
        ):
            return True
        pending = {}
        for node, page in self.pages:
            if isinstance(page, HistoryPage):
                pending[node, page.checkpoint.scope] = page.has_more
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
        return any(pending.values())

    def gameplay(self) -> Iterator[tuple[RoomId, HistoryRecord]]:
        """Yield one unambiguous full gameplay observation per room and UID."""
        for item in self.entries:
            if isinstance(item.record, HistoryRecord):
                yield item.room, item.record

    def counts(self, *by: Dimension) -> Counter[tuple[_GroupValue, ...]]:
        """Group full gameplay by event by default. A run includes its RoomId."""
        by = by or ("event",)
        if not set(by).issubset(get_args(Dimension)):
            message = f"expected timeline dimensions from {get_args(Dimension)}"
            raise ValueError(message)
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
            "projected_only": sum(
                e.record is None and not e.conflict for e in self.entries
            ),
            "conflicts": sum(e.conflict for e in self.entries),
            "incomplete": self.incomplete,
        }


def _occurrences(node: str, page: Page) -> Iterator[tuple[RoomId, Occurrence]]:
    validate_node(node)
    if isinstance(page, TelemetryHistory):
        room = RoomId(node, page.source.room)
        for hit in chain(page.gameplay.hits, page.coverage.hits):
            yield room, Occurrence(page, hit)
        return
    rooms = page.selection.rooms if isinstance(page, HistoryPage) else (page.room,)
    units = {f"dst-{number:03}.service": RoomId(node, number) for number in rooms}
    for row in page.observations:
        if row.unit not in units:
            message = "observation unit does not belong to its selected rooms"
            raise ValueError(message)
        yield units[row.unit], Occurrence(page, row)


def _hit_identity(source: RoomStream, hit: TelemetryHit) -> dict[str, str]:
    return {
        "event_name": hit.event_name,
        "attributes.dst.shard.name": hit.shard,
        "attributes.log.record.uid": hit.uid,
        "resource.attributes.dst.cluster.name": source.cluster,
        "resource.attributes.service.instance.id": source.instance_id,
        "resource.attributes.service.name": source.service_name,
        "resource.attributes.service.namespace": source.service_namespace,
    }


def _same_scalar(value: object, text: str) -> bool:
    if isinstance(value, bool):
        return text == ("true" if value else "false")
    if isinstance(value, float):
        try:
            # Both copies encode the same OTLP double, so no tolerance applies.
            return float(text) == value  # ruff: ignore[float-equality-comparison]
        except ValueError:
            return False
    return not isinstance(value, (str, int)) or text == str(value)


def _agrees(record: _Record, fields: dict[str, list[str]]) -> bool:
    """Compare projected fields against known scalar types in the full record."""
    headers = {
        **{f"attributes.{k}": v for k, v in record.attributes.items()},
        **{f"resource.attributes.{k}": v for k, v in record.resource.items()},
        "event_name": record.event["event"]
        if isinstance(record, HistoryRecord)
        else _COVERAGE,
        "attributes.dst.shard.name": record.shard,
        "resource.attributes.dst.cluster.name": record.cluster,
    }
    body = record.event["data"] if isinstance(record, HistoryRecord) else record.data
    for key, texts in fields.items():
        if key.startswith("body."):
            expected = list(_values(body, key.removeprefix("body.").split(".")))
            if not expected:
                continue
        elif key in headers:
            expected = [headers[key]]
        else:
            continue
        # Netdata may omit nulls, including those between repeated values.
        expected = [value for value in expected if value is not None]
        if len(expected) != len(texts) or not all(
            map(_same_scalar, expected, texts, strict=True)
        ):
            return False
    return True


def _projection(source: RoomStream, hit: TelemetryHit) -> dict[str, list[str]]:
    fields: dict[str, list[str]] = defaultdict(list)
    for key, value in hit.fields:
        fields[key].append(value)
    for key, value in _hit_identity(source, hit).items():
        fields[key] = [value]
    return fields


def _same_value(left: object, right: object) -> bool:
    """Preserve OTLP boolean, integer and double types at every depth."""
    if isinstance(left, dict) and isinstance(right, dict):
        return left.keys() == right.keys() and all(
            _same_value(value, right[key]) for key, value in left.items()
        )
    if isinstance(left, list) and isinstance(right, list):
        return len(left) == len(right) and all(
            map(_same_value, left, right, strict=True)
        )
    return type(left) is type(right) and left == right


def _same_record(left: _Record, right: _Record) -> bool:
    return type(left) is type(right) and all(
        _same_value(getattr(left, f.name), getattr(right, f.name))
        for f in fields(left)
        if f.name not in {"cursor", "receipt_time"}
    )


def _entry(room: RoomId, uid: str, copies: list[Occurrence]) -> TimelineEntry:
    when = min(item.observed_timestamp_ns for item in copies)
    full = None
    conflict = False
    known: dict[str, list[str]] = {}
    for item in copies:
        row = item.row
        conflict |= item.observed_timestamp_ns != when
        if not isinstance(row, TelemetryHit):
            if full is not None and not _same_record(row, full):
                conflict = True
            if full is None or (full.cursor is None and row.cursor is not None):
                full = row
        elif len(copies) > 1 and isinstance(item.page, TelemetryHistory):
            for key, values in _projection(item.page.source, row).items():
                conflict |= known.setdefault(key, values) != values
    if full is not None and known:
        conflict |= not _agrees(full, known)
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
    """Merge a finite selection of (node, page) pairs in source scan order.

    Journal receipt and game clocks remain on each original record.
    Netdata's timestamp_ns carries the current producer's observation timestamp.

    Returns:
        One entry for each observed room and UID, in observation order.

    Raises:
        ValueError: Invalid observation window, node or room attribution.
    """
    if (
        type(since_ns) is not int
        or type(until_ns) is not int
        or not 0 <= since_ns < until_ns
    ):
        message = "require a positive observation window in integer Unix nanoseconds"
        raise ValueError(message)
    pages = tuple(pages)
    groups: dict[tuple[RoomId, str], list[Occurrence]] = defaultdict(list)
    for node, page in pages:
        for room, item in _occurrences(node, page):
            if since_ns <= item.observed_timestamp_ns < until_ns:
                groups[room, item.row.uid].append(item)
    entries = [_entry(*key, copies) for key, copies in groups.items()]
    entries.sort(key=lambda e: (e.observed_timestamp_ns, e.room, e.uid))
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
        raise ValueError(message)
    rooms = tuple(RoomId(node, number).number for number in numbers)
    if not rooms or any(RoomId(node, s.room).number not in rooms for s in streams):
        message = "select rooms including every requested Netdata stream"
        raise ValueError(message)
    if bool(streams) != (netdata is not None):
        message = "supply both netdata and its known room streams"
        raise ValueError(message)
    return rooms


def _valid_row(row: _Record | TelemetryHit) -> bool:
    """Check the fields used to merge and group rows from external readers."""
    if not isinstance(row.uid, str) or not row.uid or not isinstance(row.shard, str):
        return False
    if isinstance(row, TelemetryHit):
        return type(row.timestamp_ns) is int
    if (
        type(row.observed_timestamp_ns) is not int
        or row.observed_timestamp_ns < 0
        or not isinstance(row.attributes, dict)
        or not isinstance(row.resource, dict)
        or not isinstance(row.cluster, str)
    ):
        return False
    if isinstance(row, CoverageChange):
        return True
    return (
        isinstance(row.event.get("data"), dict)
        and isinstance(row.event["nonce"], str)
        and type(row.event["generation"]) is int
        and isinstance(row.event["session_id"], str | None)
    )


def _matches(row: _Record | TelemetryHit, where: EventFilter) -> bool:
    if where.shards and row.shard not in where.shards:
        return False
    if isinstance(row, CoverageChange):
        return True
    name = row.event_name if isinstance(row, TelemetryHit) else row.event["event"]
    if name == _COVERAGE:
        return isinstance(row, TelemetryHit)
    if name not in (where.events or _EVENTS):
        return False
    if where.userid is None:
        return True
    if isinstance(row, HistoryRecord):
        return any(user == where.userid for _, user in row.participants())
    for role in event_userid_fields(name):
        ids = row.values(f"body.{role}")
        if where.userid in ids and ("[]" in role or len(set(ids)) == 1):
            return True
    return False


def _check_journal(
    page: HistoryPage,
    expected: HistorySelection,
    page_size: int,
    previous: HistoryPage | None,
) -> None:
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
        raise ValueError(message)
    if previous is not None and (
        page.reader != previous.reader
        or page.user != previous.user
        or page.checkpoint.scope != previous.checkpoint.scope
    ):
        message = "journal source changed during pagination"
        raise ValueError(message)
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
            not _valid_row(row) or not _matches(row, expected.where)
            for row in page.observations
        )
    ):
        message = "invalid journal row or row outside the requested selection"
        raise ValueError(message)


def _check_telemetry(
    result: TelemetryHistory,
    source: RoomStream,
    where: EventFilter,
    start: int,
    end: int,
    limit: int,
) -> None:
    if (
        type(result.source.room) is not int
        or result.source != source
        or result.where != where
        or result.fields
        or result.limit != limit
    ):
        message = "Netdata result does not match the requested stream, filter or limit"
        raise ValueError(message)
    second = 10**9
    if (
        _unix_ns(result.since) != start
        or _unix_ns(result.until) != end
        or _unix_ns(result.native_since) != start // second * second
        or _unix_ns(result.native_until) != (end + second - 1) // second * second
    ):
        message = "Netdata search returned a different time window"
        raise ValueError(message)
    for page, coverage in ((result.gameplay, False), (result.coverage, True)):
        if not len(page.hits) <= page.returned_candidates <= limit:
            message = "Netdata page exceeds its candidate budget"
            raise ValueError(message)
        for hit in page.hits:
            identity = _hit_identity(source, hit)
            if (
                not _valid_row(hit)
                or (hit.event_name == _COVERAGE) != coverage
                or not start <= hit.timestamp_ns < end
                or not _matches(hit, where)
                or any(
                    not isinstance(k, str)
                    or not isinstance(v, str)
                    or identity.get(k, v) != v
                    for k, v in hit.fields
                )
            ):
                message = "Netdata row does not match the requested stream or selection"
                raise ValueError(message)


async def read_timeline(
    host: HistorySource,
    node: str,
    numbers: Sequence[int],
    *,
    since: datetime,
    until: datetime,
    where: EventFilter | None = None,
    receipt_since: datetime | None = None,
    receipt_until: datetime | None = None,
    namespace: str | None = None,
    page_size: int = 500,
    max_pages: int = 10,
    netdata: NetdataLogs | None = None,
    streams: Sequence[RoomStream] = (),
    limit: int = 200,
) -> Timeline:
    """Read a bounded observation window from one node and its known Agent streams.

    Journal receipts default to the same window. Extend receipt_until for delayed
    delivery. Each Netdata stream has separate gameplay and coverage limits.
    A page outside its requested scope is discarded and reported in failures.

    Returns:
        A timeline retaining successful pages and any source failures.

    Raises:
        ValueError: Invalid bounds, room selection or budget.
    """
    where = EventFilter.resolve(where)
    streams = tuple(streams)
    rooms = _selected_rooms(host, node, numbers, netdata, streams)
    if any(type(n) is not int or n < 1 for n in (page_size, max_pages, limit)):
        message = "page_size, max_pages and limit must be positive integers"
        raise ValueError(message)
    start, end = _unix_ns(since), _unix_ns(until)
    lower = _utc(since if receipt_since is None else receipt_since)
    upper = _utc(until if receipt_until is None else receipt_until)
    if not 0 <= start < end or not 0 <= _unix_ns(lower) < _unix_ns(upper):
        message = "require positive observation and receipt windows"
        raise ValueError(message)
    pages: list[tuple[str, Page]] = []
    failures = []
    selection = HistorySelection(rooms, lower, upper, namespace, where=where)
    previous = None
    try:
        async for page in read_history(
            host,
            rooms,
            since=lower,
            until=upper,
            namespace=namespace,
            where=where,
            page_size=page_size,
        ):
            _check_journal(page, selection, page_size, previous)
            pages.append((node, page))
            previous = page
            if len(pages) >= max_pages:
                break
    except Exception as error:
        failures.append(HistoryFailure(node, selection, error.with_traceback(None)))
    if netdata is not None:
        for source in dict.fromkeys(streams):
            try:
                result = await netdata.search(
                    source, since=since, until=until, where=where, limit=limit
                )
                _check_telemetry(result, source, where, start, end, limit)
            except Exception as error:
                failures.append(
                    HistoryFailure(node, source, error.with_traceback(None))
                )
            else:
                pages.append((node, result))
    return merge_history(pages, since_ns=start, until_ns=end, failures=failures)

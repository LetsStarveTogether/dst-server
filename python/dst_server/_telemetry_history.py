"""Structured Netdata searches over the Agent instances attributed to a room."""

from dataclasses import dataclass
from datetime import UTC, datetime
from typing import Any, Literal, Self

from ._history import CoverageChange, EventFilter, HistoryRecord
from ._native import MAX_ROOM_SLOT
from ._records import Record, error
from .logs import NetdataLogRecord


@dataclass(frozen=True, slots=True)
class RoomStream(Record):
    """One historical Agent instance attributed to a room."""

    number: int
    service_name: str
    service_namespace: str
    cluster: str
    instance_id: str
    tenant: str | None = None

    @classmethod
    def from_journal(
        cls, record: HistoryRecord | CoverageChange, *, tenant: str | None = None
    ) -> Self:
        """Bind a stream using a journal observation with the producer resource."""
        resource = record.resource
        instance = resource.get("service.instance.id")
        service = resource.get("service.name")
        namespace = resource.get("service.namespace", "")
        if record.cursor is None or resource.get("dst.cluster.name") != record.cluster:
            message = (
                "room attribution requires a journal record with its cluster resource"
            )
            raise error(code="invalid", message=message)
        digits = record.unit[4:7]
        number = int(digits) if digits.isdecimal() else -1
        if (
            not 0 <= number <= MAX_ROOM_SLOT
            or record.unit != f"dst-{number:03}.service"
        ):
            message = "journal entry requires an emitting room unit"
            raise error(code="invalid", message=message)
        if (
            not isinstance(instance, str)
            or not instance.strip()
            or not isinstance(service, str)
            or not service
            or not isinstance(namespace, str)
        ):
            message = "journal entry does not establish a room stream"
            raise error(code="invalid", message=message)
        return cls(number, service, namespace, record.cluster, instance, tenant)


@dataclass(frozen=True, slots=True)
class TelemetryHit(NetdataLogRecord):
    uid: str
    event_name: str
    shard: str


@dataclass(frozen=True, slots=True)
class TelemetryPage(Record):
    hits: tuple[TelemetryHit, ...]
    matched_candidates: int | None
    returned_candidates: int
    distinct_uids: int
    unverified: int
    truncated: bool | None
    error: str | None
    file_status: Literal[
        "unknown", "diagnostics", "no_files", "files_found", "observed"
    ]
    diagnostics: str
    diagnostics_truncated: bool


@dataclass(frozen=True, slots=True)
class TelemetryHistory(Record):
    source: RoomStream
    filter: EventFilter
    since: datetime
    until: datetime
    native_since: datetime
    native_until: datetime
    fields: tuple[str, ...]
    limit: int
    gameplay: TelemetryPage
    coverage: TelemetryPage

    @classmethod
    def from_native(cls, raw: dict[str, Any]) -> Self:
        return cls.from_dict(
            raw["selection"]
            | {
                "native_since": datetime.fromtimestamp(raw["since"], UTC),
                "native_until": datetime.fromtimestamp(raw["until"], UTC),
                "gameplay": raw["gameplay"],
                "coverage": raw["coverage"],
            }
        )

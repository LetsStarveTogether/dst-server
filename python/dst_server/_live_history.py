"""Subscribe to gameplay and capture changes before a journal backfill."""

import asyncio
from collections.abc import AsyncGenerator, AsyncIterator
from contextlib import AsyncExitStack, asynccontextmanager
from dataclasses import asdict, dataclass
from datetime import UTC, datetime
from typing import Any, Literal, Self, TypedDict

from ._history import (
    CoverageChange,
    EventFilter,
    HistoryPage,
    HistoryRecord,
    HistorySelection,
    RejectionReason,
    _failure,
    _native_row,
    iter_history,
)
from ._native import Subscription
from ._records import Record, error
lazy from .management import LocalHost

type LiveStream = Literal["events", "lifecycle"]


class LiveRejection(TypedDict, closed=True):
    index: int
    reason: RejectionReason


@dataclass(frozen=True, slots=True)
class LiveHistoryBatch(Record):
    """A transport error ends its stream. A native final batch may contain records."""

    number: int
    stream: LiveStream
    observations: tuple[HistoryRecord | CoverageChange, ...]
    auxiliary: tuple[dict[str, Any], ...]
    rejections: tuple[LiveRejection, ...]
    dropped: int | None
    closed: bool
    error: Exception | None = None
    observation_indices: tuple[int, ...] = ()
    auxiliary_indices: tuple[int, ...] = ()

    def to_dict(self) -> dict[str, Any]:
        result = Record.to_dict(self)
        if self.error is not None:
            result["error"] = _failure(self.error)
        return result


_STREAMS: tuple[LiveStream, ...] = ("events", "lifecycle")
_MAX_BATCH = 512


type _Queue = asyncio.Queue[LiveHistoryBatch]


async def _pump(
    number: int,
    stream: LiveStream,
    sub: Subscription,
    predicate: dict[str, object],
    queue: _Queue,
    max_items: int,
) -> None:
    while True:
        batch = None
        try:
            batch = await sub.next_history(max_items, predicate)
            rows = tuple(
                _native_row(row, unit=f"dst-{number:03}.service")
                for row in batch["observations"]
            )
            result = LiveHistoryBatch.from_dict(
                batch | {"number": number, "stream": stream, "observations": rows}
            )
        except Exception as exc:
            result = LiveHistoryBatch(
                number,
                stream,
                (),
                (),
                (),
                batch["dropped"] if batch is not None else None,
                batch["closed"] if batch is not None else False,
                exc,
            )
        await queue.put(result)
        if result.closed or result.error is not None:
            return


class LiveHistory:
    """The two subscriptions are active when this object is returned."""

    def __init__(
        self, host: LocalHost, number: int, filter: EventFilter, queue: _Queue
    ) -> None:
        self.registered_at = datetime.now(UTC)
        self._queue = queue
        self._host = host
        self._number = number
        self._filter = filter
        self._closed: set[LiveStream] = set()

    def backfill(
        self,
        since: datetime,
        *,
        until: datetime,
        namespace: str | None = None,
        page_size: int | None = None,
        timeout: float | None = None,
    ) -> AsyncIterator[HistoryPage]:
        """Read a journal receipt window [since, until) for reconciliation by UID.

        A record published before registration can reach the journal afterwards.
        Advance to elapsed receipt times on subsequent reads to pick up delayed records.
        Returns:
            Pages of journal entries visible in that window.
        """
        return iter_history(
            self._host,
            HistorySelection(
                (self._number,), since, until, namespace, filter=self._filter
            ),
            page_size=page_size,
            timeout=timeout,
        )

    def __aiter__(self) -> Self:
        return self

    async def __anext__(self) -> LiveHistoryBatch:
        try:
            batch = await self._queue.get()
        except asyncio.QueueShutDown:
            raise StopAsyncIteration from None
        if batch.closed or batch.error is not None:
            self._closed.add(batch.stream)
            if len(self._closed) == len(_STREAMS):
                self._queue.shutdown()
        return batch


@asynccontextmanager
async def subscribe_history(
    host: LocalHost,
    number: int,
    *,
    filter: EventFilter | None = None,
    buffer_batches: int = 8,
    max_items: int = 128,
) -> AsyncGenerator[LiveHistory]:
    """Drain both streams into a bounded queue with their native drop counts."""
    if type(buffer_batches) is not int or buffer_batches < 1:
        message = "buffer_batches must be a positive integer"
        raise error(code="invalid", message=message)
    if type(max_items) is not int or not 1 <= max_items <= _MAX_BATCH:
        message = f"max_items must be an integer in 1..{_MAX_BATCH}"
        raise error(code="invalid", message=message)
    selected = EventFilter.resolve(filter)
    predicate = asdict(selected)
    queue: _Queue = asyncio.Queue(buffer_batches)
    tasks = []
    async with AsyncExitStack() as stack:
        client = await stack.enter_async_context(await host.connect(number))
        try:
            for stream in _STREAMS:
                sub = await stack.enter_async_context(await client.subscribe(stream))
                reader = sub._subscription  # ruff: ignore[private-member-access]
                tasks.append(
                    asyncio.create_task(
                        _pump(number, stream, reader, predicate, queue, max_items)
                    )
                )
            yield LiveHistory(host, number, selected, queue)
        finally:
            for task in tasks:
                task.cancel()
            queue.shutdown(immediate=True)
            await asyncio.gather(*tasks, return_exceptions=True)

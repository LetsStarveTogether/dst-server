# ruff: file-ignore[async-function-with-timeout, private-member-access, too-many-public-methods]
"""Route operations to named hosts and serialize work on each room."""

import asyncio
from collections import defaultdict, deque
from collections.abc import Awaitable, Callable, Generator, Iterable, Mapping
from contextlib import AsyncExitStack, contextmanager
from dataclasses import asdict, replace
from functools import partial
from itertools import islice
from types import MappingProxyType
from typing import Any, Self, Unpack
lazy from datetime import datetime
lazy from os import PathLike

from ._cleanup import finish
from ._operations import _Operations
from ._records import Failure, error
from .identity import RoomId, validate_node
lazy from . import _native
lazy from ._native import DstError, _OperationSnapshot
lazy from ._operations import (
    Diagnose,
    Diagnosis,
    HostStatus,
    Operation,
    RoomOutcome,
    _Prepared,
    outcomes,
)
lazy from .activity import ActivityOptions, ActivityPage, PlayerReport, _query, _window
lazy from .archive import ClusterArchive
lazy from .config import ClusterConfig, ClusterSettings, ConfigSource, _cluster
lazy from .history import HistoryCheckpoint, HistoryPage, HistorySelection
lazy from .host import LocalHost, RoomSource, definition
lazy from .remote import RemoteHost
lazy from .rooms import Room, RoomInfo, RoomSpec

_MAX_BATCH = 1024


def _first[T](*values: T | None) -> T | None:
    return next((value for value in values if value is not None), None)


def _failure(
    room_id: RoomId, cause: Exception, *, accepted: bool = False
) -> RoomOutcome[Any]:
    submitted = None
    if isinstance(cause, DstError):
        code = getattr(cause, "code", "internal")
        submitted = getattr(cause, "submitted", None)
    elif isinstance(cause, (TimeoutError, ConnectionError)):
        code = "unknown"
    elif isinstance(cause, (TypeError, ValueError, OverflowError)):
        code = "invalid"
    else:
        code = "internal"
    return RoomOutcome(
        room_id,
        "unknown" if code == "unknown" else "failed",
        True if accepted else submitted,
        error=Failure(code, str(cause), getattr(cause, "details", None)),
    )


def _interrupted[T](
    row: RoomOutcome[T], reason: str, *, accepted: bool = False
) -> RoomOutcome[T]:
    if row.state == "done" or row.error is not None:
        return row
    submitted = True if accepted else row.submitted
    return replace(
        row,
        submitted=submitted,
        error=Failure(reason, f"batch {reason}", {"submitted": submitted}),
    )


class BatchCancelled(asyncio.CancelledError):
    """Cancellation with the results and pending states in input order."""

    def __init__(self, results: list[RoomOutcome[Any]], *args: object) -> None:
        super().__init__(*args)
        self.results = results


class Manager(_Operations[RoomId]):
    """Serialize room operations per RoomId. Player statistics read independently."""

    def __init__(
        self,
        nodes: Iterable[LocalHost | RemoteHost],
        *,
        concurrency: int | None = None,
        stop_on_error: bool | None = None,
        batch_timeout: float | None = None,
        lifecycle_timeout: float | None = None,
        history_page_size: int | None = None,
        history_timeout: float | None = None,
    ) -> None:
        registered: dict[str, LocalHost | RemoteHost] = {}
        for host in nodes:
            validate_node(host.node)
            if host.node in registered:
                raise error(code="invalid", message=f"duplicate node {host.node!r}")
            registered[host.node] = host
        self.nodes = MappingProxyType(registered)
        self._concurrency = concurrency
        self._stop_on_error = stop_on_error
        self._batch_timeout = batch_timeout
        self._lifecycle_timeout = lifecycle_timeout
        self._history_page_size = history_page_size
        self._history_timeout = history_timeout
        only = next(iter(registered.values())) if len(registered) == 1 else None
        limit, _, _ = self._options(False, only)
        self._slots = asyncio.Semaphore(limit)
        self._locks: dict[tuple[str, int], asyncio.Lock] = defaultdict(asyncio.Lock)
        self._jobs: set[asyncio.Future[Any]] = set()

    def _options(
        self,
        mutating: bool,
        host: LocalHost | RemoteHost | None,
        concurrency: int | None = None,
        stop_on_error: bool | None = None,
        timeout: float | None = None,
    ) -> tuple[int, bool, float | None]:
        concurrency = _first(
            concurrency,
            self._concurrency,
            host.concurrency if host is not None else None,
        )
        stop_on_error = _first(
            stop_on_error,
            self._stop_on_error,
            host.stop_on_error if host is not None else None,
        )
        timeout = _first(
            timeout,
            self._batch_timeout,
            host.batch_timeout if host is not None else None,
        )
        if concurrency is not None and type(concurrency) is not int:
            raise error(code="invalid", message="concurrency must be an integer")
        if stop_on_error is not None and type(stop_on_error) is not bool:
            raise error(code="invalid", message="stop_on_error must be a boolean")
        if timeout is not None and type(timeout) not in {int, float}:
            raise error(code="invalid", message="timeout must be a number")
        try:
            limit, stop = _OperationSnapshot.batch_options(
                mutating, concurrency, stop_on_error, timeout
            )
        except OverflowError as cause:
            raise error(code="invalid", message=str(cause)) from cause
        return limit, stop, timeout

    def _node(self, name: str) -> LocalHost | RemoteHost:
        if name not in self.nodes:
            raise error(code="invalid", message=f"node {name!r} is not registered")
        return self.nodes[name]

    def _local(self, name: str) -> LocalHost:
        host = self._node(name)
        if isinstance(host, RemoteHost):
            raise error(
                code="unsupported", message="this operation requires a local host"
            )
        return host

    def _prepare[T](self, node: str, operation: Operation[T]) -> _Prepared[T]:
        host = self._node(node)
        return operation._prepare(
            remote=isinstance(host, RemoteHost),
            lifecycle_timeout=_first(self._lifecycle_timeout, host.lifecycle_timeout),
        )

    @contextmanager
    def _pending(self) -> Generator[None]:
        # Track the request without waiting for its caller's unrelated work.
        done = asyncio.get_running_loop().create_future()
        self._jobs.add(done)
        try:
            yield
        finally:
            self._jobs.remove(done)
            done.set_result(None)

    async def _lock(self, stack: AsyncExitStack, rooms: Iterable[RoomId]) -> None:
        # Overlapping multi-room requests acquire locks in the same order.
        for key in sorted({(room.node, room.number) for room in rooms}):
            await stack.enter_async_context(self._locks[key])

    async def _run[T](
        self,
        rooms: RoomId | Iterable[RoomId],
        operation: Callable[[], Awaitable[T]],
        *,
        batch: bool = False,
        discard: Callable[[T], None] | None = None,
    ) -> T:
        async def run(held: AsyncExitStack) -> T:
            async with held:
                return await operation()

        async with AsyncExitStack() as waiting:
            waiting.enter_context(self._pending())
            await self._lock(waiting, (rooms,) if isinstance(rooms, RoomId) else rooms)
            if not batch:
                await waiting.enter_async_context(self._slots)
            # Only the submitted job owns the locks once its caller can leave.
            job = asyncio.create_task(run(waiting.pop_all()), eager_start=True)
            self._jobs.add(job)
            job.add_done_callback(self._jobs.discard)
        try:
            return await asyncio.shield(job)
        except asyncio.CancelledError:

            def cleanup(done: asyncio.Future[T]) -> None:
                if not done.cancelled() and done.exception() is None and discard:
                    discard(done.result())

            job.add_done_callback(cleanup)
            raise

    async def wait(self) -> None:
        """Drain queued calls and submitted jobs, including those whose caller left."""
        while self._jobs:
            await asyncio.wait(tuple(self._jobs))

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, exc_type: object, *_: object) -> None:
        await finish(self.wait(), propagating=exc_type is not None)

    async def operate[T](self, room: RoomId, operation: Operation[T]) -> T:
        prepared = self._prepare(room.node, operation)
        host = self.nodes[room.node]
        return await self._run(room, lambda: host._dispatch(room.number, prepared))

    async def diagnose(self, room: RoomId) -> Diagnosis:
        return await self.operate(room, Diagnose())

    async def deploy(self, room: RoomId) -> RoomInfo:
        host = self._node(room.node)
        return await self._run(room, lambda: host._deploy(room.number))

    async def create(self, room: RoomId, source: RoomSource) -> RoomSpec:
        host = self._local(room.node)._host
        configured = await definition(room.number, source)
        return RoomSpec.from_room(
            await self._run(room, lambda: host.create(configured))
        )

    async def get_room(self, room: RoomId) -> Room:
        host = self._local(room.node)._host
        return await self._run(room, lambda: host.load(room.number))

    async def get_config(self, room: RoomId) -> ClusterConfig:
        return (await self.get_room(room)).cluster

    async def replace_config(self, room: RoomId, source: ConfigSource) -> ClusterConfig:
        host = self._local(room.node)._host
        config = (await _cluster(source))._native
        return await self._run(room, lambda: host.replace_config(room.number, config))

    async def patch_config(self, room: RoomId, settings: ClusterSettings) -> None:
        host = self._local(room.node)._host
        patch = settings._native
        await self._run(room, lambda: host.patch_config(room.number, patch))

    async def export(
        self,
        room: RoomId,
        *,
        require_stopped: bool = False,
        client_compatible: bool = False,
        compression_level: int | None = None,
    ) -> ClusterArchive:
        """Capture under the room lock. The caller owns the returned archive."""
        host = self._node(room.node)
        return await self._run(
            room,
            lambda: host._export(
                room.number,
                require_stopped=require_stopped,
                client_compatible=client_compatible,
                compression_level=compression_level,
            ),
            discard=lambda archive: archive.close(),
        )

    async def get_player_stats(
        self,
        survivor_id: str,
        *,
        rooms: Iterable[RoomId] | None = None,
        since: datetime | None = None,
        until: datetime | None = None,
    ) -> PlayerReport:
        """Count overlapping play intervals once, including across different hosts."""
        ids = (
            None if rooms is None else [room.to_dict() for room in self._targets(rooms)]
        )
        raw = await _native.get_player_stats(
            [(name, host._host) for name, host in self.nodes.items()],
            survivor_id,
            {"rooms": ids, **_window(since, until)},
        )
        return PlayerReport.from_dict(raw)

    async def read_activity(
        self, room: RoomId, **options: Unpack[ActivityOptions]
    ) -> ActivityPage:
        host = self._node(room.node)._host
        query = _query(options)
        raw = await self._run(
            room, lambda: _native.read_activity(host, room.number, query)
        )
        return ActivityPage.from_dict(raw)

    async def backup_activity(
        self, room: RoomId, destination: str | PathLike[str]
    ) -> None:
        host = self._node(room.node)._host
        await self._run(
            room, lambda: _native.backup_activity(host, room.number, destination)
        )

    async def restore_activity(self, room: RoomId, source: str | PathLike[str]) -> None:
        host = self._local(room.node)._host
        await self._run(
            room, lambda: _native.restore_activity(host, room.number, source)
        )

    async def read_history(
        self,
        node: str,
        selection: HistorySelection,
        *,
        page_size: int | None = None,
        checkpoint: HistoryCheckpoint | None = None,
        timeout: float | None = None,
    ) -> HistoryPage:
        host = self._node(node)
        query = {
            "selection": selection.to_native(),
            "page_size": _first(
                page_size,
                self._history_page_size,
                host.history_page_size,
                _native.DEFAULT_HISTORY_PAGE_SIZE,
            ),
            "checkpoint": asdict(checkpoint) if checkpoint else None,
        }
        timeout = _first(timeout, self._history_timeout, host.history_timeout)
        raw = await self._run(
            (RoomId(node, number) for number in selection.rooms),
            lambda: host._host.history_page(query, timeout),
        )
        return HistoryPage.from_native(raw)

    def _targets(self, rooms: Iterable[RoomId]) -> tuple[RoomId, ...]:
        targets = tuple(islice(rooms, _MAX_BATCH + 1))
        if len(targets) > _MAX_BATCH:
            raise error(
                code="invalid", message=f"at most {_MAX_BATCH} rooms are allowed"
            )
        for room_id in targets:
            if not isinstance(room_id, RoomId) or room_id.node not in self.nodes:
                raise error(
                    code="invalid",
                    message="batch requires RoomId values on registered nodes",
                )
        if len({(room.node, room.number) for room in targets}) != len(targets):
            raise error(code="invalid", message="duplicate RoomId in batch")
        return targets

    async def batch[T](
        self,
        rooms: Iterable[RoomId],
        operation: Operation[T],
        *,
        concurrency: int | None = None,
        stop_on_error: bool | None = None,
        timeout: float | None = None,
    ) -> list[RoomOutcome[T]]:
        """Preflight the whole batch, then return one outcome per input in order."""
        start = asyncio.get_running_loop().time()
        targets = self._targets(rooms)
        by_node = {
            node: self._prepare(node, operation)
            for node in dict.fromkeys(room.node for room in targets)
        }
        first = (
            next(iter(by_node.values()))
            if by_node
            else operation._prepare(
                remote=False,
                lifecycle_timeout=self._lifecycle_timeout,
            )
        )
        only = self.nodes[targets[0].node] if len(by_node) == 1 else None
        limit, stop, duration = self._options(
            first.snapshot.mutating, only, concurrency, stop_on_error, timeout
        )
        deadline = None if duration is None else start + duration
        prepared = [by_node[room.node].tracked() for room in targets]
        results: list[RoomOutcome[T]] = [
            RoomOutcome(room, "not_started", False) for room in targets
        ]

        def interrupted(reason: str) -> list[RoomOutcome[T]]:
            return [
                _interrupted(row, reason, accepted=op.snapshot.submitted)
                for row, op in zip(results, prepared, strict=True)
            ]

        if deadline is not None and asyncio.get_running_loop().time() >= deadline:
            return interrupted("timeout")
        try:
            with self._pending():
                async with asyncio.timeout_at(deadline):
                    await self._dispatch(results, prepared, limit, stop, deadline)
        except TimeoutError:
            return interrupted("timeout")
        except asyncio.CancelledError as cause:
            raise BatchCancelled(interrupted("cancelled"), *cause.args) from cause
        return [
            replace(
                row,
                error=Failure("not_ready", "batch stopped after an earlier failure"),
            )
            if row.state == "not_started" and row.error is None
            else row
            for row in results
        ]

    async def _execute[T](self, room: RoomId, request: _Prepared[T]) -> RoomOutcome[T]:
        try:
            value = await self.nodes[room.node]._dispatch(room.number, request)
        except Exception as cause:
            return _failure(room, cause, accepted=request.snapshot.submitted)
        return RoomOutcome(room, "done", True, value)

    async def _dispatch[T](
        self,
        results: list[RoomOutcome[T]],
        prepared: list[_Prepared[T]],
        limit: int,
        stop_on_error: bool,
        deadline: float | None,
    ) -> None:
        owner = asyncio.current_task()
        cancellations = owner.cancelling() if owner else 0
        targets = deque(enumerate(results))
        waiting: dict[int, asyncio.Task[Any]] = {}

        async def submit(index: int, room: RoomId) -> None:
            waiting.pop(index, None)
            # A waiter can wake before TaskGroup propagates parent cancellation.
            if owner and owner.cancelling() > cancellations:
                return
            if deadline is not None and asyncio.get_running_loop().time() >= deadline:
                results[index] = _interrupted(results[index], "timeout")
                return
            results[index] = RoomOutcome(room, "unknown", None)
            results[index] = await self._execute(room, prepared[index])
            if stop_on_error and results[index].state != "done":
                targets.clear()
                for task in waiting.values():
                    task.cancel()

        async def worker() -> None:
            task = asyncio.current_task()
            while targets:
                index, row = targets.popleft()
                if task is not None:
                    waiting[index] = task
                await self._run(
                    row.room_id, partial(submit, index, row.room_id), batch=True
                )

        async with asyncio.TaskGroup() as group:
            for _ in range(min(limit, len(results))):
                group.create_task(worker(), eager_start=True)

    async def provision(
        self,
        node: str,
        sources: Mapping[int, RoomSource],
        *,
        concurrency: int | None = None,
        stop_on_error: bool | None = None,
        timeout: float | None = None,
    ) -> list[RoomOutcome[RoomSpec]]:
        """Create rooms in input order, then reload and read back all written rooms."""
        start = asyncio.get_running_loop().time()
        host = self._local(node)
        targets = self._targets(RoomId(node, n) for n in sources)
        limit, stop, duration = self._options(
            True, host, concurrency, stop_on_error, timeout
        )
        deadline = None if duration is None else start + duration

        def pending(reason: str) -> list[RoomOutcome[RoomSpec]]:
            return [
                _interrupted(RoomOutcome(room, "not_started", False), reason)
                for room in targets
            ]

        async with AsyncExitStack() as stack:
            stack.enter_context(self._pending())
            try:
                async with asyncio.timeout_at(deadline):
                    rooms = [
                        await definition(t.number, sources[t.number]) for t in targets
                    ]
                    await self._lock(stack, targets)
            except TimeoutError:
                return pending("timeout")
            except asyncio.CancelledError as cause:
                raise BatchCancelled(pending("cancelled"), *cause.args) from cause
            remaining = (
                None
                if deadline is None
                else max(0, deadline - asyncio.get_running_loop().time())
            )
            job, cancel = host._host.provision(rooms, limit, stop, remaining)
            try:
                raw = await asyncio.shield(job)
            except asyncio.CancelledError as cause:
                cancel()
                raw = await finish(job, propagating=True)
                raise BatchCancelled(
                    outcomes(node, raw, RoomSpec.from_room), *cause.args
                ) from cause
            return outcomes(node, raw, RoomSpec.from_room)

    async def _match_template(
        self, row: RoomOutcome[HostStatus], template: str
    ) -> RoomOutcome[HostStatus] | None:
        if row.state != "done":
            return row
        try:
            info = await self.get_public_info(row.room_id)
        except Exception as cause:
            return _failure(row.room_id, cause)
        return row if info.template == template else None

    async def _list_rooms(self, node: str) -> list[RoomOutcome[HostStatus]]:
        known = (RoomId(n, k) for n, k in self._locks if n == node)
        return await self._run(known, self.nodes[node]._list_rooms)

    async def list_rooms(
        self,
        *,
        nodes: Iterable[str] | None = None,
        numbers: Iterable[int] | None = None,
        template: str | None = None,
        active: str | None = None,
    ) -> dict[str, list[RoomOutcome[HostStatus]] | DstError]:
        """Keep node and room errors. Only template filters read public info."""
        names = tuple(self.nodes if nodes is None else dict.fromkeys(nodes))
        selected = None if numbers is None else tuple(numbers)
        for name in names:
            self._node(name)
            if selected is not None:
                self._targets(RoomId(name, n) for n in selected)

        async def collect(node: str) -> list[RoomOutcome[HostStatus]] | DstError:
            try:
                rows = await self._list_rooms(node)
            except DstError as cause:
                return cause
            results = [
                row
                for row in rows
                if (selected is None or row.number in selected)
                and (row.value is None or active is None or row.value.active == active)
            ]
            if template is None:
                return results
            matches = await asyncio.gather(
                *(self._match_template(row, template) for row in results)
            )
            return [row for row in matches if row is not None]

        with self._pending():
            values = await asyncio.gather(*(collect(name) for name in names))
        return dict(zip(names, values, strict=True))

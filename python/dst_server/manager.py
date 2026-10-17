"""Route room operations to local and remote hosts in one event loop."""

import asyncio
import builtins
import math
from collections import defaultdict
from collections.abc import Awaitable, Callable, Generator, Iterable, Mapping
from contextlib import AsyncExitStack, contextmanager
from dataclasses import dataclass
from functools import partial
from itertools import islice
from types import MappingProxyType
from typing import Any, Literal, Self, TypedDict, Unpack, overload

from ._cleanup import finish
from ._native import _OperationSnapshot, _snapshot
from .identity import RoomId, validate_node
from .remote import RemoteHost
lazy from .archive import ClusterArchive
lazy from .host import Host, _call, _gentleman_shutdown
lazy from .management import (
    DiagnoseOperation,
    Diagnosis,
    EditOperation,
    HostError,
    HostRequest,
    HostStatus,
    LifecycleOperation,
    ModUpdate,
    PublicInfoOperation,
    RoomDefinition,
    RoomError,
    SetPolicyOperation,
    StatusRequest,
    Submission,
    SubmitOperation,
    UpdateModsOperation,
)
lazy from .settings import Room, RoomInfo

_MAX_BATCH = 1024


class _BatchOptions(TypedDict, total=False, closed=True):
    ordered: bool
    timeout: float | None


@dataclass(frozen=True, slots=True)
class RoomResult[T = Any]:
    """A snapshot. On interruption, submitted records dispatch to the host API."""

    room: RoomId
    status: Literal["done", "failed", "unknown", "not_started"]
    value: T | None = None
    error: RoomError | None = None


def _failure(room: RoomId, error: Exception | HostError) -> RoomResult:
    if isinstance(error, Exception):
        if isinstance(error, (TimeoutError, ConnectionError)):
            fallback = "unknown"
        elif isinstance(error, (ValueError, TypeError, OverflowError)):
            fallback = "invalid"
        else:
            fallback = "internal"
        error = {
            "code": getattr(error, "code", None) or fallback,
            "message": str(error),
            "details": getattr(error, "details", None),
        }
    status = "unknown" if error["code"] == "unknown" else "failed"
    return RoomResult(room, status, error={"details": None, **error})


def _interrupted[T](row: RoomResult[T], reason: str) -> RoomResult[T]:
    if row.status == "done" or row.error is not None:
        return row
    return RoomResult(
        row.room,
        row.status,
        error={
            "code": reason,
            "message": f"batch {reason}",
            "details": {"submitted": row.status == "unknown"},
        },
    )


class BatchCancelled(asyncio.CancelledError):
    """Cancellation with the confirmed results and pending states in input order."""

    def __init__(self, results: list[RoomResult], *args: object) -> None:
        super().__init__(*args)
        self.results = results


class Manager:
    """Serialize calls per RoomId, with one concurrency limit across nodes."""

    def __init__(
        self,
        nodes: Mapping[str, Host | RemoteHost],
        *,
        concurrency: int = 8,
        deployments: Mapping[str, Callable[[int], Room]] | None = None,
    ) -> None:
        if type(concurrency) is not int or concurrency < 1:
            message = "concurrency must be a positive integer"
            raise ValueError(message)
        self.nodes = MappingProxyType(dict(nodes))
        if len({id(host) for host in self.nodes.values()}) != len(self.nodes):
            message = "each host must have a single node name"
            raise ValueError(message)
        self._deployments = dict(deployments or {})
        for name, host in self.nodes.items():
            validate_node(name)
            if isinstance(host, RemoteHost) and host.node != name:
                message = f"remote host does not match node {name!r}"
                raise ValueError(message)
        for name in self._deployments:
            if name not in self.nodes or isinstance(self.nodes[name], RemoteHost):
                message = f"deployment requires a registered local node: {name!r}"
                raise ValueError(message)
        self._slots = asyncio.Semaphore(concurrency)
        self._locks: dict[tuple[str, int], asyncio.Lock] = defaultdict(asyncio.Lock)
        self._jobs: set[asyncio.Future[Any]] = set()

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

    def _finished(self, job: asyncio.Future[Any]) -> None:
        self._jobs.discard(job)
        if not job.cancelled():
            job.exception()  # The caller may already have left.

    async def _run[T](
        self,
        room: RoomId | None,
        operation: Callable[[], Awaitable[T]],
        *,
        discard: Callable[[T], None] | None = None,
    ) -> T:
        async def run(held: AsyncExitStack) -> T:
            async with held:
                return await operation()

        async with AsyncExitStack() as waiting:
            waiting.enter_context(self._pending())
            if room is not None:
                await waiting.enter_async_context(self._locks[room.node, room.number])
            await waiting.enter_async_context(self._slots)
            # Only the submitted job owns the locks once its caller can leave.
            job = asyncio.create_task(run(waiting.pop_all()), eager_start=True)
            self._jobs.add(job)
            job.add_done_callback(self._finished)
        try:
            return await asyncio.shield(job)
        except asyncio.CancelledError:
            if discard is not None:

                def cleanup(done: asyncio.Future[T]) -> None:
                    if not done.cancelled() and done.exception() is None:
                        discard(done.result())

                if job.done():
                    cleanup(job)
                else:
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

    @overload
    async def operate(self, room: RoomId, request: StatusRequest) -> HostStatus: ...

    @overload
    async def operate(self, room: RoomId, request: SubmitOperation) -> Submission: ...

    @overload
    async def operate(
        self, room: RoomId, request: LifecycleOperation
    ) -> HostStatus | Submission: ...

    @overload
    async def operate(self, room: RoomId, request: PublicInfoOperation) -> RoomInfo: ...

    @overload
    async def operate(self, room: RoomId, request: DiagnoseOperation) -> Diagnosis: ...

    @overload
    async def operate(
        self, room: RoomId, request: UpdateModsOperation
    ) -> ModUpdate: ...

    @overload
    async def operate(self, room: RoomId, request: SetPolicyOperation) -> None: ...

    @overload
    async def operate(self, room: RoomId, request: EditOperation) -> RoomDefinition: ...

    @overload
    async def operate(self, room: RoomId, request: HostRequest) -> Any: ...

    async def operate(self, room: RoomId, request: HostRequest) -> Any:
        host = self.nodes[room.node]
        snapshot = _snapshot(request, remote=isinstance(host, RemoteHost))
        return await self._run(room, lambda: host.operate(room.number, snapshot))

    async def call(
        self, room: RoomId, method: str, arguments: Mapping[str, object] | None = None
    ) -> Any:
        return await self.operate(room, _call(method, arguments))

    async def status(self, room: RoomId, *, game: bool = True) -> HostStatus:
        return await self.operate(room, {"operation": "status", "game": game})

    async def gentleman_shutdown(
        self,
        rooms: Iterable[RoomId],
        message: str | None = None,
        *,
        interval: float = 10.0,
        delay: float = 120.0,
    ) -> builtins.list[RoomResult[HostStatus]]:
        """Shut down rooms independently and return outcomes in input order."""
        return await self.batch(
            rooms, _gentleman_shutdown(message, interval, delay), ordered=False
        )

    async def public_info(self, room: RoomId, address: str | None = None) -> RoomInfo:
        return await self.operate(
            room, {"operation": "public_info", "address": address}
        )

    async def export(
        self,
        room: RoomId,
        *,
        stopped: bool = False,
        client_compatible: bool = False,
        compression_level: int = 9,
    ) -> ClusterArchive:
        """Capture under the room lock. The caller owns the returned archive."""
        host = self.nodes[room.node]
        return await self._run(
            room,
            lambda: host.export(
                room.number,
                stopped=stopped,
                client_compatible=client_compatible,
                compression_level=compression_level,
            ),
            discard=lambda archive: archive.close(),
        )

    async def deploy(self, room: RoomId) -> RoomInfo:
        """Create from the node's configured definition and return public info."""
        host = self.nodes[room.node]

        async def create() -> RoomInfo:
            if isinstance(host, RemoteHost):
                return await host.deploy(room.number)
            factory = self._deployments.get(room.node)
            if factory is None:
                message = f"no deployment configured for node {room.node!r}"
                raise ValueError(message)
            definition = factory(room.number)
            if definition.number != room.number:
                message = "deployment definition has the wrong room number"
                raise ValueError(message)
            return (await host.create(definition)).public_info()

        return await self._run(room, create)

    def _targets(self, rooms: Iterable[RoomId]) -> tuple[RoomId, ...]:
        targets = tuple(islice(rooms, _MAX_BATCH + 1))
        if len(targets) > _MAX_BATCH:
            message = f"at most {_MAX_BATCH} rooms are allowed"
            raise ValueError(message)
        for room in targets:
            if not isinstance(room, RoomId) or room.node not in self.nodes:
                message = "batch requires RoomId values on registered nodes"
                raise ValueError(message)
        if len({(room.node, room.number) for room in targets}) != len(targets):
            message = "duplicate RoomId in batch"
            raise ValueError(message)
        return targets

    @overload
    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: StatusRequest,
        **options: Unpack[_BatchOptions],
    ) -> builtins.list[RoomResult[HostStatus]]: ...

    @overload
    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: SubmitOperation,
        **options: Unpack[_BatchOptions],
    ) -> builtins.list[RoomResult[Submission]]: ...

    @overload
    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: LifecycleOperation,
        **options: Unpack[_BatchOptions],
    ) -> builtins.list[RoomResult[HostStatus | Submission]]: ...

    @overload
    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: PublicInfoOperation,
        **options: Unpack[_BatchOptions],
    ) -> builtins.list[RoomResult[RoomInfo]]: ...

    @overload
    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: DiagnoseOperation,
        **options: Unpack[_BatchOptions],
    ) -> builtins.list[RoomResult[Diagnosis]]: ...

    @overload
    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: UpdateModsOperation,
        **options: Unpack[_BatchOptions],
    ) -> builtins.list[RoomResult[ModUpdate]]: ...

    @overload
    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: SetPolicyOperation,
        **options: Unpack[_BatchOptions],
    ) -> builtins.list[RoomResult[None]]: ...

    @overload
    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: EditOperation,
        **options: Unpack[_BatchOptions],
    ) -> builtins.list[RoomResult[RoomDefinition]]: ...

    @overload
    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: HostRequest,
        **options: Unpack[_BatchOptions],
    ) -> builtins.list[RoomResult]: ...

    async def batch(
        self,
        rooms: Iterable[RoomId],
        request: HostRequest,
        *,
        ordered: bool = True,
        timeout: float | None = None,  # ruff: ignore[async-function-with-timeout]
    ) -> builtins.list[RoomResult]:
        """Count queue time in the deadline. Ordered batches stop at the first error.

        Remote targets trigger checks for support, wait limits and encoded size.
        A DstError during these checks leaves every room untouched.

        Returns:
            One outcome per input, in input order, even when the deadline expires.

        Raises:
            ValueError: Invalid options, duplicate rooms or unregistered nodes.
            BatchCancelled: Caller cancellation, with a snapshot in results.
        """
        if type(ordered) is not bool:
            message = "ordered must be a boolean"
            raise ValueError(message)
        if timeout is not None and (
            type(timeout) not in {int, float}
            or timeout < 0
            or not math.isfinite(timeout)
        ):
            message = "timeout must be finite and nonnegative"
            raise ValueError(message)
        deadline = (
            None if timeout is None else asyncio.get_running_loop().time() + timeout
        )
        targets = self._targets(rooms)
        snapshot = _snapshot(
            request,
            remote=any(
                isinstance(self.nodes[room.node], RemoteHost) for room in targets
            ),
        )
        results = [RoomResult(room, "not_started") for room in targets]
        try:
            with self._pending():
                async with asyncio.timeout_at(deadline):
                    await self._dispatch(results, snapshot, ordered, deadline)
        except TimeoutError:
            return [_interrupted(row, "timeout") for row in results]
        except asyncio.CancelledError as error:
            cancelled = [_interrupted(row, "cancelled") for row in results]
            raise BatchCancelled(cancelled, *error.args) from error
        return results

    async def _dispatch(
        self,
        results: builtins.list[RoomResult],
        request: _OperationSnapshot,
        ordered: bool,
        deadline: float | None,
    ) -> None:
        if deadline is not None and asyncio.get_running_loop().time() >= deadline:
            raise TimeoutError
        owner = asyncio.current_task()
        cancellations = owner.cancelling() if owner else 0

        async def submit(index: int, room: RoomId) -> None:
            # A waiter can wake before TaskGroup propagates parent cancellation.
            if owner and owner.cancelling() > cancellations:
                return
            if deadline is not None and asyncio.get_running_loop().time() >= deadline:
                results[index] = _interrupted(results[index], "timeout")
                return
            results[index] = RoomResult(room, "unknown")
            try:
                value = await self.nodes[room.node].operate(room.number, request)
            except Exception as error:
                results[index] = _failure(room, error)
            else:
                results[index] = RoomResult(room, "done", value)

        async with asyncio.TaskGroup() as group:
            for index in range(len(results)):
                room = results[index].room
                run = self._run(room, partial(submit, index, room))
                if not ordered:
                    group.create_task(run, eager_start=True)
                else:
                    await run
                    if results[index].status != "done":
                        break

    async def _match_template(
        self, row: RoomResult[HostStatus], template: str
    ) -> RoomResult[HostStatus] | None:
        if row.status != "done":
            return row
        try:
            info = await self.public_info(row.room)
            return row if info["template"] == template else None
        except Exception as error:
            return _failure(row.room, error)

    async def list(
        self,
        *,
        nodes: Iterable[str] | None = None,
        numbers: Iterable[int] | None = None,
        template: str | None = None,
        active: str | None = None,
    ) -> dict[str, builtins.list[RoomResult[HostStatus]] | Exception]:
        """Keep node and room failures. Only template selection reads public info."""
        names = tuple(self.nodes if nodes is None else dict.fromkeys(nodes))
        selected = None if numbers is None else tuple(numbers)

        async def fetch(node: str) -> builtins.list[RoomResult[HostStatus]]:
            wanted = None if selected is None else {RoomId(node, n) for n in selected}
            rows = await self._run(None, self.nodes[node].list)
            results: list[RoomResult[HostStatus]] = []
            for row in rows:
                room = RoomId(node, row["number"])
                if wanted is not None and room not in wanted:
                    continue
                outcome = row["result"]
                if not outcome["ok"]:
                    results.append(_failure(room, outcome["error"]))
                elif active is None or outcome["value"]["active"] == active:
                    results.append(RoomResult(room, "done", outcome["value"]))
            if template is None:
                return results
            matches = await asyncio.gather(
                *(self._match_template(row, template) for row in results)
            )
            return [row for row in matches if row is not None]

        async def collect(
            node: str,
        ) -> builtins.list[RoomResult[HostStatus]] | Exception:
            try:
                return await fetch(node)
            except Exception as error:
                return error

        with self._pending():
            values = await asyncio.gather(*(collect(name) for name in names))
        return dict(zip(names, values, strict=True))

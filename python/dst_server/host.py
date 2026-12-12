# ruff: file-ignore[async-function-with-timeout, too-many-public-methods]
"""Local management and operations shared with a remote host."""

from collections.abc import Callable, Iterable, Mapping
from contextlib import asynccontextmanager
from dataclasses import asdict
from typing import TYPE_CHECKING, TypedDict, Unpack, cast
lazy from collections.abc import AsyncGenerator, Sequence
lazy from os import PathLike
lazy from typing import Self

from ._operations import _Operations
from ._records import error
from .identity import RoomId
lazy from ._native import DEFAULT_HISTORY_PAGE_SIZE
lazy from ._native import Host as _Host
lazy from ._native import RemoteHost as _RemoteHost
lazy from ._operations import (
    Diagnose,
    Diagnosis,
    Edit,
    HostStatus,
    Operation,
    Permissions,
    RoomOutcome,
    _Prepared,
    outcomes,
)
lazy from .archive import ClusterArchive
lazy from .client import AgentClient
lazy from .config import ClusterConfig, ClusterSettings, ConfigSource, _cluster
lazy from .history import HistoryCheckpoint, HistoryPage, HistorySelection
lazy from .logs import (
    JournalQuery,
    JournalResult,
    JournalStream,
    _journal_result,
    _query_native,
)
lazy from .rooms import Room, RoomInfo, RoomSpec, RoomStore

if TYPE_CHECKING:
    from .remote import RemoteHost

type RoomSource = RoomSpec | ConfigSource


async def definition(number: int, source: RoomSource) -> Room:
    if isinstance(source, RoomSpec):
        return source.room(number)
    return RoomSpec(cluster=await _cluster(source)).room(number)


class _HostDefaults(TypedDict, total=False, closed=True):
    lifecycle_timeout: float | None
    batch_timeout: float | None
    concurrency: int | None
    stop_on_error: bool | None
    announcement_interval: float | None
    history_page_size: int | None


class _BatchOptions(TypedDict, total=False, closed=True):
    concurrency: int | None
    stop_on_error: bool | None
    timeout: float | None


class _HostOperations[T: _Host | _RemoteHost](_Operations[int]):
    def __init__(
        self,
        host: T,
        node: str,
        *,
        lifecycle_timeout: float | None = None,
        batch_timeout: float | None = None,
        concurrency: int | None = None,
        stop_on_error: bool | None = None,
        announcement_interval: float | None = None,
        history_page_size: int | None = None,
    ) -> None:
        self._host = host
        self._node = node
        self.lifecycle_timeout = lifecycle_timeout
        self.concurrency = concurrency
        self.stop_on_error = stop_on_error
        self.batch_timeout = batch_timeout
        self._announcement_interval = announcement_interval
        self.history_page_size = history_page_size
        from .manager import Manager  # ruff: ignore[import-outside-top-level]

        self._manager = Manager([cast("LocalHost | RemoteHost", self)])

    @property
    def node(self) -> str:
        return self._node

    async def list_rooms(self) -> list[RoomOutcome[HostStatus]]:
        return outcomes(self.node, await self._host.list(), HostStatus.from_dict)

    async def operate[R](self, number: int, request: Operation[R] | _Prepared[R]) -> R:
        if isinstance(request, Operation):
            return await self._manager.operate(RoomId(self.node, number), request)
        return request.decode(await self._host.operate(number, request.snapshot))

    async def batch[R](
        self,
        numbers: Iterable[int],
        request: Operation[R],
        **options: Unpack[_BatchOptions],
    ) -> list[RoomOutcome[R]]:
        return await self._manager.batch(
            (RoomId(self.node, number) for number in numbers),
            request,
            **options,
        )

    async def wait(self) -> None:
        await self._manager.wait()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, exc_type: object, *args: object) -> None:
        await self._manager.__aexit__(exc_type, *args)

    async def announce(
        self,
        number: int,
        message: str,
        *,
        count: int = 1,
        interval: float | None = None,
    ) -> bool:
        if interval is None:
            interval = self._announcement_interval
        arguments: dict[str, object] = {"message": message, "count": count}
        if interval is not None:
            arguments["interval"] = interval
        return await self.call(number, "announce", arguments)

    async def export(
        self,
        number: int,
        *,
        stopped: bool = False,
        client_compatible: bool = False,
        compression_level: int | None = None,
    ) -> ClusterArchive:
        """Close the archive after use. With stopped=True the room must be inactive."""
        archive = await self._host.export(
            number,
            stopped=stopped,
            client_compatible=client_compatible,
            compression_level=compression_level,
        )
        return ClusterArchive._from_native(archive)  # ruff: ignore[private-member-access]

    async def read_history(
        self,
        selection: HistorySelection,
        *,
        page_size: int | None = None,
        checkpoint: HistoryCheckpoint | None = None,
        timeout: float | None = None,
    ) -> HistoryPage:
        if page_size is None:
            page_size = self.history_page_size
        raw = await self._host.history_page(
            {
                "selection": selection.to_native(),
                "page_size": DEFAULT_HISTORY_PAGE_SIZE
                if page_size is None
                else page_size,
                "checkpoint": asdict(checkpoint) if checkpoint else None,
            },
            timeout,
        )
        return HistoryPage.from_native(raw)


class LocalHost(_HostOperations["_Host"]):
    """Manage services on this machine. Only configuration is used on creation."""

    def __init__(
        self,
        root: str | PathLike[str],
        quadlet_dir: str | PathLike[str] | None = None,
        *,
        node: str = "local",
        systemctl: str | PathLike[str] | None = None,
        journalctl: str | PathLike[str] | None = None,
        user: bool = False,
        command_timeout: float | None = None,
        log_timeout: float | None = None,
        port_start: int | None = None,
        port_end: int | None = None,
        deployment: Callable[[int], RoomSpec] | None = None,
        **defaults: Unpack[_HostDefaults],
    ) -> None:
        host = _Host(
            root,
            quadlet_dir,
            systemctl=systemctl,
            journalctl=journalctl,
            user=user,
            command_timeout=command_timeout,
            log_timeout=log_timeout,
            port_start=port_start,
            port_end=port_end,
        )
        super().__init__(host, node, **defaults)
        self._command_timeout = command_timeout
        self._deployment = deployment

    @property
    def user(self) -> bool:
        return self._host.user

    @property
    def rooms(self) -> RoomStore:
        return self._host.rooms

    def is_managed(self, number: int) -> bool:
        """Read the ownership marker in the selected room's Quadlet."""
        return self._host.is_managed(number)

    def units(self, number: int) -> list[str]:
        return self._host.units(number)

    async def get_room(self, number: int) -> Room:
        return await self._host.load(number)

    async def get_config(self, number: int) -> ClusterConfig:
        return (await self.get_room(number)).cluster

    async def replace_config(self, number: int, source: ConfigSource) -> ClusterConfig:
        return await self._manager.replace_config(RoomId(self.node, number), source)

    async def patch_config(self, number: int, settings: ClusterSettings) -> None:
        await self._manager.patch_config(RoomId(self.node, number), settings)

    async def edit_fields(
        self,
        number: int,
        changes: Sequence[tuple[str, object]] = (),
        *,
        unset: Sequence[str] = (),
    ) -> None:
        await self.operate(number, Edit(changes, unset))

    async def create(self, number: int, source: RoomSource) -> RoomSpec:
        return await self._manager.create(RoomId(self.node, number), source)

    async def deploy(self, number: int) -> RoomInfo:
        if self._deployment is None:
            raise error(
                code="invalid",
                message=f"no deployment configured for node {self.node!r}",
            )
        room = await self._host.create(self._deployment(number).room(number))
        return room.public_info()

    async def provision(
        self,
        sources: Mapping[int, RoomSource],
        **options: Unpack[_BatchOptions],
    ) -> list[RoomOutcome[RoomSpec]]:
        return await self._manager.provision(
            self.node,
            sources,
            **options,
        )

    async def diagnose(self, number: int) -> Diagnosis:
        return await self.operate(number, Diagnose())

    async def ban(
        self, number: int, userid: str, *, seconds: int | None = None
    ) -> None:
        """Set a ban; seconds=None replaces any timed ban with a permanent ban."""
        await self.call(number, "ban", {"userid": userid, "seconds": seconds})

    async def unban(self, number: int, userid: str) -> None:
        """Remove a permanent ban; native temporary bans expire on their own."""
        await self.call(number, "unban", {"userid": userid})

    async def whitelist(self, number: int, userid: str) -> None:
        await self.call(number, "whitelist", {"userid": userid})

    async def unwhitelist(self, number: int, userid: str) -> None:
        await self.call(number, "unwhitelist", {"userid": userid})

    async def set_admin(self, number: int, userid: str, *, enabled: bool) -> None:
        await self.call(number, "set_admin", {"userid": userid, "enabled": enabled})

    async def is_blocked(self, number: int, userid: str) -> bool:
        """Read permanent blacklist membership; native temporary bans are excluded."""
        return await self.call(number, "is_blocked", {"userid": userid})

    async def is_admin(self, number: int, userid: str) -> bool:
        return await self.call(number, "is_admin", {"userid": userid})

    async def is_whitelisted(self, number: int, userid: str) -> bool:
        return await self.call(number, "is_whitelisted", {"userid": userid})

    async def get_blocklist(self, number: int) -> list[str]:
        """Read permanent blacklist membership; native temporary bans are excluded."""
        return await self.call(number, "blocklist")

    async def get_permissions(self, number: int) -> Permissions:
        """Read stored permission IDs; temporary bans are not in these files."""
        return Permissions.from_dict(await self.call(number, "read_permissions"))

    async def connect(self, number: int) -> AgentClient:
        return AgentClient(
            await self._host.connect(number),
            command_timeout=self._command_timeout,
            announcement_interval=self._announcement_interval,
        )

    async def journal(
        self,
        numbers: Sequence[int],
        request: JournalQuery | None = None,
        *,
        timeout: float | None = None,
    ) -> JournalResult:
        result = await self._host.journal(numbers, _query_native(request), timeout)
        return _journal_result(result)

    @asynccontextmanager
    async def follow_journal(
        self, numbers: Sequence[int], request: JournalQuery | None = None
    ) -> AsyncGenerator[JournalStream]:
        async with JournalStream(
            await self._host.follow_journal(numbers, _query_native(request))
        ) as stream:
            yield stream

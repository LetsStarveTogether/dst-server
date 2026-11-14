# ruff: file-ignore[async-function-with-timeout, too-many-public-methods]
"""Local management and operations shared with a remote host."""

from collections.abc import Callable, Iterable, Mapping
from contextlib import asynccontextmanager
from typing import TYPE_CHECKING, TypedDict, Unpack, cast
lazy from collections.abc import AsyncGenerator, Sequence
lazy from datetime import datetime
lazy from os import PathLike
lazy from typing import Self

from ._operations import _Operations
from ._records import error
from .identity import RoomId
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
lazy from .activity import ActivityOptions, ActivityPage, PlayerReport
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
        return source.to_room(number)
    return RoomSpec(cluster=await _cluster(source)).to_room(number)


class _HostDefaults(TypedDict, total=False, closed=True):
    lifecycle_timeout: float | None
    batch_timeout: float | None
    concurrency: int | None
    stop_on_error: bool | None
    announcement_interval: float | None
    history_page_size: int | None
    history_timeout: float | None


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
        history_timeout: float | None = None,
    ) -> None:
        self._host = host
        self._node = node
        self.lifecycle_timeout = lifecycle_timeout
        self.concurrency = concurrency
        self.stop_on_error = stop_on_error
        self.batch_timeout = batch_timeout
        self._announcement_interval = announcement_interval
        self.history_page_size = history_page_size
        self.history_timeout = history_timeout
        from .manager import Manager  # ruff: ignore[import-outside-top-level]

        self._manager = Manager([cast("LocalHost | RemoteHost", self)])

    @property
    def node(self) -> str:
        return self._node

    async def list_rooms(self) -> list[RoomOutcome[HostStatus]]:
        return await self._manager._list_rooms(self.node)  # ruff: ignore[private-member-access]

    async def _list_rooms(self) -> list[RoomOutcome[HostStatus]]:
        return outcomes(self.node, await self._host.list(), HostStatus.from_dict)

    async def deploy(self, room: int) -> RoomInfo:
        """Create the room using the node's configured deployment."""
        return await self._manager.deploy(RoomId(self.node, room))

    async def operate[R](self, room: int, operation: Operation[R]) -> R:
        return await self._manager.operate(RoomId(self.node, room), operation)

    async def _dispatch[R](self, number: int, request: _Prepared[R]) -> R:
        return request.decode(await self._host.operate(number, request.snapshot))

    async def batch[R](
        self,
        rooms: Iterable[int],
        operation: Operation[R],
        **options: Unpack[_BatchOptions],
    ) -> list[RoomOutcome[R]]:
        return await self._manager.batch(
            (RoomId(self.node, number) for number in rooms),
            operation,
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
        room: int,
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
        return await self.call(room, "announce", arguments)

    async def export(
        self,
        room: int,
        *,
        require_stopped: bool = False,
        client_compatible: bool = False,
        compression_level: int | None = None,
    ) -> ClusterArchive:
        """Require an inactive service only when require_stopped is set."""
        return await self._manager.export(
            RoomId(self.node, room),
            require_stopped=require_stopped,
            client_compatible=client_compatible,
            compression_level=compression_level,
        )

    async def _export(
        self,
        room: int,
        *,
        require_stopped: bool,
        client_compatible: bool,
        compression_level: int | None,
    ) -> ClusterArchive:
        archive = await self._host.export(
            room,
            require_stopped=require_stopped,
            client_compatible=client_compatible,
            compression_level=compression_level,
        )
        return ClusterArchive._from_native(archive)  # ruff: ignore[private-member-access]

    async def get_player_stats(
        self,
        survivor_id: str,
        *,
        rooms: Iterable[int] | None = None,
        since: datetime | None = None,
        until: datetime | None = None,
    ) -> PlayerReport:
        ids = None if rooms is None else (RoomId(self.node, n) for n in rooms)
        return await self._manager.get_player_stats(
            survivor_id, rooms=ids, since=since, until=until
        )

    async def read_activity(
        self, room: int, **options: Unpack[ActivityOptions]
    ) -> ActivityPage:
        """Read settled records. Pass page.next as after with the same filters."""
        return await self._manager.read_activity(RoomId(self.node, room), **options)

    async def backup_activity(
        self, room: int, destination: str | PathLike[str]
    ) -> None:
        """Write a consistent, standalone Turso snapshot to a new file."""
        await self._manager.backup_activity(RoomId(self.node, room), destination)

    async def read_history(
        self,
        selection: HistorySelection,
        *,
        page_size: int | None = None,
        checkpoint: HistoryCheckpoint | None = None,
        timeout: float | None = None,
    ) -> HistoryPage:
        return await self._manager.read_history(
            self.node,
            selection,
            page_size=page_size,
            checkpoint=checkpoint,
            timeout=timeout,
        )


class LocalHost(_HostOperations["_Host"]):
    """Manage services on this machine. Only configuration is used on creation."""

    async def restore_activity(self, room: int, source: str | PathLike[str]) -> None:
        """Replace statistics while the Agent is stopped. Old cursors become invalid."""
        await self._manager.restore_activity(RoomId(self.node, room), source)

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
        self._deployment = deployment

    @property
    def user(self) -> bool:
        return self._host.user

    @property
    def rooms(self) -> RoomStore:
        return self._host.rooms

    def is_managed(self, room: int) -> bool:
        """Read the ownership marker in the selected room's Quadlet."""
        return self._host.is_managed(room)

    def units(self, room: int) -> list[str]:
        return self._host.units(room)

    async def get_room(self, room: int) -> Room:
        return await self._manager.get_room(RoomId(self.node, room))

    async def get_config(self, room: int) -> ClusterConfig:
        return (await self.get_room(room)).cluster

    async def replace_config(self, room: int, source: ConfigSource) -> ClusterConfig:
        return await self._manager.replace_config(RoomId(self.node, room), source)

    async def patch_config(self, room: int, settings: ClusterSettings) -> None:
        await self._manager.patch_config(RoomId(self.node, room), settings)

    async def edit_fields(
        self,
        room: int,
        changes: Sequence[tuple[str, object]] = (),
        *,
        unset: Sequence[str] = (),
    ) -> None:
        await self.operate(room, Edit(changes, unset))

    async def create(self, room: int, source: RoomSource) -> RoomSpec:
        return await self._manager.create(RoomId(self.node, room), source)

    async def _deploy(self, room: int) -> RoomInfo:
        if self._deployment is None:
            raise error(
                code="invalid",
                message=f"no deployment configured for node {self.node!r}",
            )
        created = await self._host.create(self._deployment(room).to_room(room))
        return created.public_info()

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

    async def diagnose(self, room: int) -> Diagnosis:
        return await self.operate(room, Diagnose())

    async def ban(self, room: int, userid: str, *, seconds: int | None = None) -> None:
        """Set a ban; seconds=None replaces any timed ban with a permanent ban."""
        await self.call(room, "ban", {"userid": userid, "seconds": seconds})

    async def unban(self, room: int, userid: str) -> None:
        """Remove a permanent ban; native temporary bans expire on their own."""
        await self.call(room, "unban", {"userid": userid})

    async def whitelist(self, room: int, userid: str) -> None:
        await self.call(room, "whitelist", {"userid": userid})

    async def unwhitelist(self, room: int, userid: str) -> None:
        await self.call(room, "unwhitelist", {"userid": userid})

    async def set_admin(self, room: int, userid: str, *, enabled: bool) -> None:
        await self.call(room, "set_admin", {"userid": userid, "enabled": enabled})

    async def is_blocked(self, room: int, userid: str) -> bool:
        """Read permanent blacklist membership; native temporary bans are excluded."""
        return await self.call(room, "is_blocked", {"userid": userid})

    async def is_admin(self, room: int, userid: str) -> bool:
        return await self.call(room, "is_admin", {"userid": userid})

    async def is_whitelisted(self, room: int, userid: str) -> bool:
        return await self.call(room, "is_whitelisted", {"userid": userid})

    async def get_blocklist(self, room: int) -> list[str]:
        """Read permanent blacklist membership; native temporary bans are excluded."""
        return await self.call(room, "blocklist")

    async def get_permissions(self, room: int) -> Permissions:
        """Read stored permission IDs; temporary bans are not in these files."""
        return Permissions.from_dict(await self.call(room, "read_permissions"))

    async def connect(self, room: int) -> AgentClient:
        return AgentClient(
            await self._host.connect(room),
            announcement_interval=self._announcement_interval,
        )

    async def journal(
        self,
        rooms: Sequence[int],
        query: JournalQuery | None = None,
        *,
        timeout: float | None = None,
    ) -> JournalResult:
        result = await self._host.journal(rooms, _query_native(query), timeout)
        return _journal_result(result)

    @asynccontextmanager
    async def follow_journal(
        self, rooms: Sequence[int], query: JournalQuery | None = None
    ) -> AsyncGenerator[JournalStream]:
        async with JournalStream(
            await self._host.follow_journal(rooms, _query_native(query))
        ) as stream:
            yield stream

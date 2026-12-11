"""Exercise routing, FIFO admission and cancellation with controlled host replies."""

import asyncio
import sys
from collections import UserDict
from io import BytesIO
from pathlib import Path
from secrets import token_hex
from typing import Any, assert_type
from unittest.mock import ANY, AsyncMock, Mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server import (
    ClusterConfig,
    DstError,
    Failure,
    LocalHost,
    Manager,
    RemoteHost,
    RoomId,
)
from dst_server.archive import ClusterArchive
from dst_server.config import Policy
from dst_server.management import (
    BatchCancelled,
    Call,
    Diagnose,
    Edit,
    GentlemanShutdown,
    GetStatus,
    HostStatus,
    Restart,
    RoomOutcome,
    Start,
    Stop,
    UpdateMods,
)
from dst_server.rooms import Catalog

NORTH = RoomId("north", 7)
SOUTH = RoomId("south", 7)
NEXT = RoomId("north", 8)
LAST = RoomId("north", 9)
REQUEST = Restart()


def mock_host(node: str = "north", *, remote: bool = False) -> AsyncMock:
    return AsyncMock(
        spec=RemoteHost if remote else LocalHost,
        node=node,
        lifecycle_timeout=None,
        batch_timeout=None,
        concurrency=None,
        stop_on_error=None,
    )


def status(number: int, active: str = "inactive") -> HostStatus:
    return HostStatus(
        number=number,
        load="loaded",
        active=active,
        sub="dead",
        job_id=0,
        desired=None,
        running=active == "active",
        units={},
        game=None,
        policy=None,
        schedule=None,
        maintenance=None,
        recovery=None,
        error=None,
        configuration_error=None,
    )


def active(room: RoomId) -> RoomOutcome[HostStatus]:
    return RoomOutcome(room, "done", True, status(room.number, "active"))


async def check_nodes() -> None:
    local, remote = mock_host(), mock_host("south", remote=True)
    with assert_raises(DstError, match="node"):
        Manager([remote, remote])
    with assert_raises(DstError, match="concurrency"):
        Manager([local], concurrency=0)
    nodes = [local, remote]
    manager = Manager(nodes)
    nodes.clear()
    assert manager.nodes["south"] is remote
    info = Catalog.lst().fleet_room(7).public_info()
    local._deploy.return_value = info
    assert await manager.deploy(NORTH) == info
    remote._deploy.return_value = info
    assert await manager.deploy(SOUTH) == info
    remote._deploy.assert_awaited_once_with(7)
    remote._dispatch.return_value = True
    assert await manager.call(SOUTH, "announce", {"message": "hello"}) is True

    with assert_raises(DstError) as unsupported:
        await manager.create(SOUTH, "ignored")
    assert unsupported.value.code == "unsupported"
    local.create.assert_not_awaited()
    failed = Failure("invalid", "broken configuration")
    local._list_rooms.return_value = [
        active(NORTH),
        RoomOutcome(NEXT, "done", True, status(8)),
        RoomOutcome(LAST, "failed", None, error=failed),
    ]
    remote._list_rooms.side_effect = DstError("unreachable")
    result = await manager.list_rooms()
    assert isinstance(result["south"], DstError)
    assert isinstance(result["north"], list)
    assert [row.room_id for row in result["north"]] == [NORTH, NEXT, LAST]
    local._dispatch.assert_not_awaited()
    local._dispatch.return_value = info
    selected = await manager.list_rooms(
        nodes=["north"], active="active", template=info.template
    )
    assert isinstance(selected["north"], list)
    first, last = selected["north"]
    assert first.room_id == NORTH
    assert first.value
    assert first.value.active == "active"
    assert last.room_id == LAST
    assert last.error == failed
    local._dispatch.assert_awaited_once_with(7, ANY)
    remote._list_rooms.assert_awaited_once()
    local._dispatch.side_effect = ValueError("broken configuration")
    selected = await manager.list_rooms(nodes=["north"], numbers=[8], template="custom")
    assert isinstance(selected["north"], list)
    (only,) = selected["north"]
    assert only.room_id == NEXT
    assert only.state == "failed"


async def check_remote_validation() -> None:
    def update(size: int) -> UpdateMods:
        return UpdateMods(
            notice={"template": "soon", "parameters": {"unused": "x" * size}}
        )

    local, remote = mock_host(), mock_host("south", remote=True)
    manager = Manager([local, remote])
    edit = Edit(unset=["/template"])
    for request, code in (
        (edit, "unsupported"),
        (Diagnose(), "unsupported"),
        (Call("read_configuration"), "unsupported"),
        (Restart(timeout=1201), "invalid"),
        (GentlemanShutdown("Maintenance {unknown}"), "invalid"),
        (GentlemanShutdown("Maintenance {when"), "invalid"),
        (update(2**20), "overflow"),
        (update(2**20 - 64), "overflow"),  # Only the full command exceeds the limit.
    ):
        for concurrency in (1, 4):
            with assert_raises(DstError) as raised:
                await manager.batch([NORTH, SOUTH], request, concurrency=concurrency)
            assert raised.value.code == code
    remote.lifecycle_timeout = 1201
    with assert_raises(DstError):
        await manager.batch([NORTH, SOUTH], Restart())
    with assert_raises(DstError) as raised:
        await manager.operate(SOUTH, edit)
    assert raised.value.code == "unsupported"
    local._dispatch.assert_not_awaited()
    remote._dispatch.assert_not_awaited()
    (row,) = await manager.batch([NORTH], edit)
    assert row.state == "done"
    local._dispatch.assert_awaited_once_with(7, ANY)
    await manager.restart(SOUTH, timeout=300)
    remote._dispatch.assert_awaited_once_with(7, ANY)

    local._dispatch.side_effect = ValueError("broken configuration")
    remote._dispatch.return_value = status(7)
    first, last = await manager.batch(
        [NORTH, SOUTH], GentlemanShutdown(), stop_on_error=False
    )
    assert first.state == "failed"
    assert last.value == status(7)
    assert await manager.gentleman_shutdown(
        SOUTH, "Closing in {minutes} min"
    ) == status(7)


async def check_templates(*, cancel: bool) -> None:
    host = mock_host()
    host._list_rooms.return_value = [
        active(RoomId("north", number)) for number in (9, 8, 7, 10)
    ]
    started, release = asyncio.Event(), asyncio.Event()

    async def info(number: int, _: object) -> Mock:
        if number == NEXT.number:
            started.set()
        await release.wait()
        if number == NEXT.number:
            raise ValueError
        if number == LAST.number:
            await asyncio.sleep(0)
        return Mock(template="custom" if number != 10 else "other")

    host._dispatch.side_effect = info
    async with Manager([host], concurrency=2) as manager:
        task = asyncio.create_task(manager.list_rooms(template="custom"))
        try:
            await started.wait()
            assert host._dispatch.await_count == 2
            if cancel:
                task.cancel()
                with assert_raises(asyncio.CancelledError):
                    await task
                waiter = asyncio.create_task(manager.wait(), eager_start=True)
                assert not waiter.done()
        finally:
            release.set()
        if cancel:
            await waiter
            assert host._dispatch.await_count == 2
        else:
            rows = (await task)["north"]
            assert isinstance(rows, list)
            assert [row.room_id for row in rows] == [LAST, NEXT, NORTH]
            assert [row.state for row in rows] == ["done", "failed", "done"]


async def check_ordered() -> None:
    host = mock_host()
    manager = Manager([host])
    with assert_raises(DstError, match="DailyWindow"):
        await manager.call(
            NORTH, "set_policy", {"policy": {"schedule": [["12:00", "03:00"]]}}
        )
    with assert_raises(DstError, match="duplicate"):
        await manager.batch([NORTH, NORTH], REQUEST)
    with assert_raises(DstError, match="registered"):
        await manager.batch([NORTH, SOUTH], REQUEST)
    with assert_raises(DstError, match="1024"):
        await manager.batch([NORTH] * 1025, REQUEST)
    invalid: list[dict[str, Any]] = [
        {"stop_on_error": 0},
        {"concurrency": False},
        {"concurrency": 0},
        {"timeout": -1},
        {"timeout": float("nan")},
    ]
    for options in invalid:
        with assert_raises(DstError):
            await manager.batch([NORTH], REQUEST, **options)
    for concurrency in (1, 3):
        expired = await manager.batch(
            [NORTH, NEXT], REQUEST, concurrency=concurrency, timeout=0
        )
        for row in expired:
            assert row.state == "not_started"
            assert row.error
            assert row.error.code == "timeout"
    host._dispatch.assert_not_awaited()

    for code, state, details, submitted in (
        ("lua", "failed", {"submitted": "data"}, None),
        ("unknown", "unknown", {"applied": True}, None),
        ("partial_failure", "failed", {}, True),
    ):
        error = DstError("reload")
        error.code = code
        error.details = details
        if submitted is not None:
            error.submitted = submitted
        host._dispatch.side_effect = [None, error]
        rows = await manager.batch([NORTH, NEXT, LAST], REQUEST)
        assert [row.state for row in rows] == ["done", state, "not_started"]
        assert rows[0].value is None
        assert rows[1].error == Failure(code, "reload", details)
        assert rows[2].error
        assert rows[2].error.code == "not_ready"
        assert [row.submitted for row in rows] == [True, submitted, False]
        assert host._dispatch.await_count == 2
        host.reset_mock()

    host._dispatch.side_effect = [ValueError(), OSError(), TimeoutError()]
    rows = await manager.batch([NORTH, NEXT, LAST], REQUEST, stop_on_error=False)
    assert [row.state for row in rows] == ["failed", "failed", "unknown"]
    assert [row.error and row.error.code for row in rows] == [
        "invalid",
        "internal",
        "unknown",
    ]


async def check_queue() -> None:
    class Alias(RoomId):  # ty: ignore[subclass-of-dataclass-with-order]
        pass

    alias = Alias("north", 7)
    host = mock_host()
    release = asyncio.Event()

    async def hold(*_: object) -> None:
        await release.wait()

    host._dispatch.side_effect = hold
    async with Manager([host]) as manager:
        with assert_raises(DstError, match="duplicate"):
            await manager.batch([NORTH, alias], REQUEST)
        locked = asyncio.create_task(manager.get_status(NORTH), eager_start=True)
        token = token_hex()
        arguments = UserDict(configuration=ClusterConfig(token=token))
        request = Call("configure", arguments)
        assert token not in repr(request)
        assert token not in repr(Edit(changes=[("/cluster/token", token)]))
        try:
            with assert_raises(DstError):
                await manager.get_status(NORTH, game=0)  # ty: ignore[invalid-argument-type]
            with assert_raises(DstError):
                await manager.get_public_info(NORTH, "host:31000")
            for path in ("/number", "/cluster/adminlist", "/cluster/~2"):
                with assert_raises(DstError):
                    await manager.batch([NORTH], Edit(unset=[path]))
            single = asyncio.create_task(
                manager.set_policy(alias, Policy(mod_auto_update=True)),
                eager_start=True,
            )
            batch = asyncio.create_task(
                manager.batch([NORTH, NEXT], request), eager_start=True
            )
            host._dispatch.assert_awaited_once_with(7, ANY)
            arguments.clear()
        finally:
            release.set()
        await asyncio.gather(locked, single, batch)
    assert [call.args[0] for call in host._dispatch.await_args_list] == [7, 7, 7, 8]


async def check_wait(*, batch: bool) -> None:
    host = mock_host()
    release, second, finish = asyncio.Event(), asyncio.Event(), asyncio.Event()

    async def operate(number: int, _: object) -> None:
        if number == NORTH.number:
            await release.wait()
        else:
            second.set()
            await finish.wait()

    host._dispatch.side_effect = operate
    async with Manager([host], concurrency=1) as manager:
        requests = (
            [manager.batch([NORTH, NEXT], REQUEST)]
            if batch
            else [manager.operate(room, REQUEST) for room in (NORTH, NEXT)]
        )
        jobs = [asyncio.create_task(call, eager_start=True) for call in requests]
        waiter = asyncio.create_task(manager.wait(), eager_start=True)
        release.set()
        try:
            await second.wait()
            assert not waiter.done()
        finally:
            finish.set()
        await asyncio.gather(*jobs, waiter)


async def check_parallel() -> None:
    north, south = mock_host(), mock_host("south")
    release, completed = asyncio.Event(), asyncio.Event()

    async def operate(_: int, __: object) -> int:
        await release.wait()
        return north._dispatch.await_count

    def fail(*_: object) -> None:
        completed.set()
        raise ValueError

    north._dispatch.side_effect, south._dispatch.side_effect = operate, fail
    async with Manager([north, south], concurrency=2) as manager:
        batch = asyncio.create_task(
            manager.batch([NORTH, SOUTH], REQUEST, concurrency=2, stop_on_error=False)
        )
        try:
            await completed.wait()
            second = asyncio.create_task(
                manager.operate(NORTH, Stop()), eager_start=True
            )
            third = asyncio.create_task(
                manager.batch([NORTH], Start()), eager_start=True
            )
            assert north._dispatch.await_count == 1
        finally:
            release.set()
        first, other = await batch
        assert first.room_id == NORTH
        assert first.value == 1
        assert other.room_id == SOUTH
        assert other.state == "failed"
        assert await second == 2
        (last,) = await third
        assert last.value == 3


async def check_stop_while_queued() -> None:
    host = mock_host()
    release = asyncio.Event()

    async def operate(number: int, _: object) -> None:
        if number == NEXT.number:
            await release.wait()
        else:
            await asyncio.sleep(0)
            raise ValueError

    host._dispatch.side_effect = operate
    async with Manager([host]) as manager:
        held = asyncio.create_task(manager.get_status(NEXT), eager_start=True)
        try:
            async with asyncio.timeout(1):
                first, blocked, skipped = await manager.batch(
                    [NORTH, NEXT, LAST], Restart(), concurrency=2
                )
            assert first.state == "failed"
            assert blocked.state == "not_started"
            assert skipped.state == "not_started"
            assert host._dispatch.await_count == 2
        finally:
            release.set()
            await held


async def check_interrupted(*, cancel: bool) -> None:
    host = mock_host()
    started, release, finished = asyncio.Event(), asyncio.Event(), asyncio.Event()

    async def operate(number: int, _: object) -> int:
        if number == NEXT.number:
            started.set()
            await release.wait()
            finished.set()
        return number

    host._dispatch.side_effect = operate
    manager = Manager([host], concurrency=1)
    rooms = [RoomId("north", n) for n in range(7, 128)]
    batch = manager.batch(rooms, REQUEST, timeout=None if cancel else 0.05)
    if cancel:
        task = asyncio.create_task(batch)
        await started.wait()
        task.cancel()
        with assert_raises(BatchCancelled) as raised:
            await task
        assert task.cancelled()
        results = raised.value.results
    else:
        results = await batch
    assert results[0].value == 7
    for row, submitted in ((results[1], None), (results[2], False)):
        assert row.error is not None
        assert row.submitted is submitted
        assert row.error.details == {"submitted": submitted}
    (queued,) = await manager.batch([NEXT], REQUEST, timeout=0.01)
    assert queued.state == "not_started"
    release.set()
    await manager.wait()
    assert finished.is_set()
    assert [row.room_id for row in results] == rooms
    assert [row.state for row in results] == [
        "done",
        "unknown",
        *(["not_started"] * 119),
    ]
    assert host._dispatch.await_count == 2


async def check_cancel_on_release() -> None:
    host = mock_host()
    release = asyncio.Event()

    async def operate(number: int, _: object) -> int:
        await release.wait()
        asyncio.get_running_loop().call_soon(task.cancel)
        return number

    host._dispatch.side_effect = operate
    async with Manager([host], concurrency=1) as manager:
        task = asyncio.create_task(
            manager.batch([NORTH, NEXT], REQUEST, stop_on_error=False), eager_start=True
        )
        release.set()
        with assert_raises(BatchCancelled) as raised:
            await task
        assert [row.state for row in raised.value.results] == ["done", "not_started"]
        host._dispatch.assert_awaited_once()


async def check_exit() -> None:
    host = mock_host()
    release, leaving = asyncio.Event(), asyncio.Event()

    async def operate(*_: object) -> None:
        await release.wait()

    async def run() -> None:
        async with Manager([host]) as manager:
            try:
                await manager.batch([NORTH], REQUEST)
            finally:
                leaving.set()

    host._dispatch.side_effect = operate
    task = asyncio.create_task(run(), eager_start=True)
    task.cancel("first")
    await leaving.wait()
    task.cancel("second")
    await asyncio.sleep(0)
    assert not task.done()
    release.set()
    with assert_raises(BatchCancelled, match="first") as raised:
        await task
    assert raised.value.results[0].state == "unknown"


async def check_export() -> None:
    host = mock_host()
    release = asyncio.Event()
    archive = ClusterArchive("room.7z", BytesIO(b"archive"))

    async def capture(*_: object, **__: object) -> ClusterArchive:
        await release.wait()
        return archive

    host._export.side_effect = capture
    host._dispatch.return_value = status(7)
    async with Manager([host], concurrency=2) as manager:
        task = asyncio.create_task(
            manager.export(NORTH, require_stopped=True), eager_start=True
        )
        task.cancel()
        with assert_raises(asyncio.CancelledError):
            await task
        after = asyncio.create_task(manager.get_status(NORTH), eager_start=True)
        try:
            assert (await manager.get_status(NEXT)).active == "inactive"
            host._dispatch.assert_awaited_once_with(8, ANY)
        finally:
            release.set()
        assert (await after).active == "inactive"
    assert archive.stream.closed
    host._export.assert_awaited_once_with(
        7, require_stopped=True, client_compatible=False, compression_level=None
    )


async def check_defaults() -> None:
    rooms = [RoomId("north", n) for n in range(12)]
    release = asyncio.Event()

    async def read(number: int, _: object) -> HostStatus:
        await release.wait()
        if number == 4:
            raise ValueError
        return status(number)

    for limit, expected in ((None, 8), (12, 12)):
        host = mock_host()
        host.concurrency = limit
        host._dispatch.side_effect = read
        release.clear()
        async with Manager([host, mock_host("south")]) as manager:
            task = asyncio.create_task(
                manager.batch(rooms, GetStatus()), eager_start=True
            )
            try:
                assert host._dispatch.await_count == expected
            finally:
                release.set()
            rows = await task
            assert_type(rows, list[RoomOutcome[HostStatus]])
            assert [row.room_id for row in rows] == rooms
            assert rows[4].state == "failed"
            assert rows[-1].value
            assert rows[-1].value.number == 11

    host = mock_host()
    async with Manager([host]) as manager:
        host._dispatch.side_effect = ValueError
        first, last = await manager.batch([LAST, NORTH], Restart())
        host._dispatch.assert_awaited_once_with(9, ANY)
        assert first.state == "failed"
        assert last.state == "not_started"
        host.reset_mock()
        rows = await manager.batch(rooms, GetStatus())
        assert all(row.state == "failed" for row in rows)
        assert host._dispatch.await_count == len(rooms)


async def main() -> None:
    async with asyncio.timeout(10):
        await check_nodes()
        await check_defaults()
        await check_remote_validation()
        await check_templates(cancel=False)
        await check_templates(cancel=True)
        await check_ordered()
        await check_queue()
        await check_wait(batch=True)
        await check_wait(batch=False)
        await check_parallel()
        await check_stop_while_queued()
        await check_interrupted(cancel=True)
        await check_interrupted(cancel=False)
        await check_cancel_on_release()
        await check_exit()
        await check_export()


if __name__ == "__main__":
    asyncio.run(main())

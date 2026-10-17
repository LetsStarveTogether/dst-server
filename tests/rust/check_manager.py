"""Exercise routing, FIFO admission and cancellation with controlled host replies."""

import asyncio
import sys
from collections import UserDict
from collections.abc import Coroutine, Mapping
from io import BytesIO
from pathlib import Path
from secrets import token_hex
from typing import Any
from unittest.mock import ANY, AsyncMock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server import (
    BatchCancelled,
    DstError,
    Host,
    Manager,
    RemoteHost,
    RoomId,
)
from dst_server.archive import ClusterArchive
from dst_server.settings import (
    ClusterConfig,
    ClusterSettings,
    Policy,
    fleet_room,
)

NORTH = RoomId("north", 7)
SOUTH = RoomId("south", 7)
NEXT = RoomId("north", 8)
LAST = RoomId("north", 9)
REQUEST = {"operation": "restart"}


async def check_nodes() -> None:
    local, remote = AsyncMock(spec=Host), AsyncMock(spec=RemoteHost)
    remote.node = "south"
    with assert_raises(ValueError, match="node"):
        Manager({"north": remote})
    with assert_raises(ValueError, match="local"):
        Manager({"south": remote}, deployments={"south": fleet_room})
    with assert_raises(ValueError, match="concurrency"):
        Manager({"north": local}, concurrency=0)
    with assert_raises(ValueError, match="no deployment"):
        await Manager({"north": local}).deploy(NORTH)
    wrong = Manager({"north": local}, deployments={"north": lambda _: fleet_room(8)})
    with assert_raises(ValueError, match="number"):
        await wrong.deploy(NORTH)
    local.create.assert_not_awaited()

    nodes = {"north": local, "south": remote}
    manager = Manager(nodes, deployments={"north": fleet_room})
    nodes.clear()
    assert manager.nodes["south"] is remote
    local.create.side_effect = lambda definition: definition
    info = await manager.deploy(NORTH)
    assert info == fleet_room(7).public_info()
    remote.deploy.return_value = {"number": 7, "name": "south"}
    assert (await manager.deploy(SOUTH))["name"] == "south"
    remote.deploy.assert_awaited_once_with(7)
    remote.operate.return_value = True
    assert await manager.call(SOUTH, "announce", {"message": "hello"}) is True

    failed = {"code": "invalid", "message": "broken configuration"}
    local.list.return_value = [
        {"number": 7, "result": {"ok": True, "value": {"active": "active"}}},
        {"number": 8, "result": {"ok": True, "value": {"active": "inactive"}}},
        {"number": 9, "result": {"ok": False, "error": failed}},
    ]
    remote.list.side_effect = OSError("unreachable")
    result = await manager.list()
    assert isinstance(result["south"], OSError)
    assert isinstance(result["north"], list)
    assert [row.room for row in result["north"]] == [NORTH, NEXT, LAST]
    local.operate.assert_not_awaited()
    local.operate.return_value = info
    selected = await manager.list(
        nodes=["north"], active="active", template=info["template"]
    )
    assert isinstance(selected["north"], list)
    first, last = selected["north"]
    assert first.room == NORTH
    assert first.value == {"active": "active"}
    assert last.room == LAST
    assert last.error == {**failed, "details": None}
    local.operate.assert_awaited_once_with(7, ANY)
    remote.list.assert_awaited_once()
    local.operate.side_effect = ValueError("broken configuration")
    selected = await manager.list(nodes=["north"], numbers=[8], template="custom")
    assert isinstance(selected["north"], list)
    (only,) = selected["north"]
    assert only.room == NEXT
    assert only.status == "failed"


async def check_gentleman_shutdown() -> None:
    local = AsyncMock(spec=Host)
    remote = AsyncMock(spec=RemoteHost, node="south")
    manager = Manager({"north": local, "south": remote})
    for message in ("Maintenance {unknown}", "Maintenance {when"):
        with assert_raises(DstError) as raised:
            await manager.gentleman_shutdown([NORTH, SOUTH], message)
        assert raised.value.code == "invalid"
    local.operate.assert_not_awaited()
    remote.operate.assert_not_awaited()

    local.operate.side_effect = ValueError("broken configuration")
    remote.operate.return_value = {"active": "inactive"}
    first, last = await manager.gentleman_shutdown([NORTH, SOUTH])
    assert first.room == NORTH
    assert first.status == "failed"
    assert last.room == SOUTH
    assert last.status == "done"
    assert last.value == {"active": "inactive"}
    (custom,) = await manager.gentleman_shutdown([SOUTH], "Closing in {minutes} min")
    assert custom.status == "done"


async def check_remote_validation() -> None:
    def update(size: int) -> dict[str, Any]:
        return {
            "operation": "update_mods",
            "notice": {"template": "soon", "parameters": {"unused": "x" * size}},
        }

    local, remote = AsyncMock(spec=Host), AsyncMock(spec=RemoteHost)
    remote.node = "south"
    manager = Manager({"north": local, "south": remote})
    edit = {"operation": "edit", "unset": ["/template"]}
    for request, code in (
        (edit, "unsupported"),
        ({"operation": "diagnose"}, "unsupported"),
        (
            {"operation": "call", "request": {"method": "read_configuration"}},
            "unsupported",
        ),
        ({"operation": "restart", "timeout": 1201}, "invalid"),
        (update(2**20), "overflow"),
        (update(2**20 - 64), "overflow"),  # Only the full command exceeds the limit.
    ):
        for ordered in (True, False):
            with assert_raises(DstError) as raised:
                await manager.batch([NORTH, SOUTH], request, ordered=ordered)
            assert raised.value.code == code
    with assert_raises(DstError) as raised:
        await manager.operate(SOUTH, edit)
    assert raised.value.code == "unsupported"
    local.operate.assert_not_awaited()
    remote.operate.assert_not_awaited()
    (row,) = await manager.batch([NORTH], edit)
    assert row.status == "done"
    local.operate.assert_awaited_once_with(7, ANY)


async def check_templates(*, cancel: bool) -> None:
    host = AsyncMock(spec=Host)
    host.list.return_value = [
        {"number": number, "result": {"ok": True, "value": {"active": "active"}}}
        for number in (9, 8, 7, 10)
    ]
    started, release = asyncio.Event(), asyncio.Event()

    async def info(number: int, _: object) -> dict[str, str]:
        if number == NEXT.number:
            started.set()
        await release.wait()
        if number == NEXT.number:
            raise ValueError
        if number == LAST.number:
            await asyncio.sleep(0)
        return {"template": "custom" if number != 10 else "other"}

    host.operate.side_effect = info
    async with Manager({"north": host}, concurrency=2) as manager:
        task = asyncio.create_task(manager.list(template="custom"))
        try:
            await started.wait()
            assert host.operate.await_count == 2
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
            assert host.operate.await_count == 2
        else:
            rows = (await task)["north"]
            assert isinstance(rows, list)
            assert [row.room for row in rows] == [LAST, NEXT, NORTH]
            assert [row.status for row in rows] == ["done", "failed", "done"]


async def check_ordered() -> None:
    host = AsyncMock(spec=Host)
    manager = Manager({"north": host})
    with assert_raises(ValueError, match="policy"):
        await manager.batch(
            [], {"operation": "set_policy", "policy": ClusterSettings()}
        )
    with assert_raises(ValueError, match="policy"):
        await manager.call(NORTH, "set_policy", {"policy": ClusterSettings()})
    changes = [("/cluster/settings", Policy())]
    with assert_raises(ValueError, match="ClusterSettings"):
        await manager.operate(NORTH, {"operation": "edit", "changes": changes})
    with assert_raises(ValueError, match="ClusterSettings"):
        await manager.call(NORTH, "edit_configuration", {"changes": changes})
    with assert_raises(ValueError, match="ClusterConfig"):
        await manager.batch(
            [NORTH],
            {
                "operation": "call",
                "request": {
                    "arguments": {"configuration": Policy()},
                    "method": "configure",
                },
            },
        )
    with assert_raises(ValueError):
        await manager.batch(
            [], {"operation": "call", "request": ["announce", {"message": "hello"}]}
        )
    with assert_raises(ValueError, match="arguments must be an object"):
        await manager.call(NORTH, "status", [])  # ty: ignore[invalid-argument-type]
    with assert_raises(ValueError, match="DailyWindow"):
        await manager.batch(
            [],
            {
                "operation": "set_policy",
                "policy": {"schedule": [["12:00", "03:00"]]},
            },
        )
    with assert_raises(ValueError, match="duplicate"):
        await manager.batch([NORTH, NORTH], REQUEST)
    with assert_raises(ValueError, match="registered"):
        await manager.batch([NORTH, SOUTH], REQUEST)
    with assert_raises(ValueError, match="1024"):
        await manager.batch([NORTH] * 1025, REQUEST)
    invalid: list[dict[str, Any]] = [
        {"ordered": 0},
        {"timeout": -1},
        {"timeout": float("nan")},
    ]
    for options in invalid:
        with assert_raises(ValueError):
            await manager.batch([NORTH], REQUEST, **options)
    for ordered in (True, False):
        expired = await manager.batch(
            [NORTH, NEXT], REQUEST, ordered=ordered, timeout=0
        )
        for row in expired:
            assert row.status == "not_started"
            assert row.error
            assert row.error["code"] == "timeout"
    host.operate.assert_not_awaited()

    for code, status in (("partial_failure", "failed"), ("unknown", "unknown")):
        error = DstError("reload")
        error.code = code
        error.details = {"applied": True}
        host.operate.side_effect = [None, error]
        rows = await manager.batch([NORTH, NEXT, LAST], REQUEST)
        assert [row.status for row in rows] == ["done", status, "not_started"]
        assert rows[0].value is None
        assert rows[1].error == {
            "code": code,
            "message": "reload",
            "details": {"applied": True},
        }
        assert host.operate.await_count == 2
        host.reset_mock()

    host.operate.side_effect = [ValueError(), OSError(), TimeoutError()]
    rows = await manager.batch([NORTH, NEXT, LAST], REQUEST, ordered=False)
    assert [row.status for row in rows] == ["failed", "failed", "unknown"]
    assert [row.error and row.error["code"] for row in rows] == [
        "invalid",
        "internal",
        "unknown",
    ]


async def check_queue() -> None:
    class Alias(RoomId):  # ty: ignore[subclass-of-dataclass-with-order]
        pass

    alias = Alias("north", 7)
    host = AsyncMock(spec=Host)
    release = asyncio.Event()

    async def hold(*_: object) -> None:
        await release.wait()

    def assert_rejected(call: Coroutine[Any, Any, object]) -> None:
        task = asyncio.create_task(call, eager_start=True)
        assert task.done()
        with assert_raises(ValueError):
            task.result()

    host.operate.side_effect = hold
    with assert_raises(ValueError, match="node"):
        Manager({"north": host, "south": host})
    async with Manager({"north": host}) as manager:
        with assert_raises(ValueError, match="duplicate"):
            await manager.batch([NORTH, alias], REQUEST)
        locked = asyncio.create_task(manager.status(NORTH), eager_start=True)
        token = token_hex()
        cluster = ClusterConfig(token=token, shards={"Surface": {"settings": {}}})
        arguments = UserDict(configuration=cluster)
        operation = {"operation": "set_policy", "policy": Policy(mod_auto_update=True)}
        request = frozendict(
            operation="call",
            request=frozendict(method="configure", arguments=arguments),
        )
        try:
            assert_rejected(manager.call(NORTH, "configure", {"configuration": {}}))
            assert_rejected(manager.status(NORTH, game=0))  # ty: ignore[invalid-argument-type]
            assert_rejected(manager.public_info(NORTH, "host:31000"))
            for path in ("/number", "/cluster/adminlist", "/cluster/~2"):
                assert_rejected(
                    manager.operate(
                        NORTH, {"operation": "edit", "changes": [(path, None)]}
                    )
                )
                assert_rejected(
                    manager.batch([NORTH], {"operation": "edit", "unset": [path]})
                )
            single = asyncio.create_task(
                manager.operate(alias, operation), eager_start=True
            )
            call = asyncio.create_task(
                manager.call(NORTH, "configure", arguments), eager_start=True
            )
            batch = asyncio.create_task(
                manager.batch([NORTH, NEXT], request), eager_start=True
            )
            host.operate.assert_awaited_once_with(7, ANY)
            operation.clear()
            arguments.clear()
        finally:
            release.set()
        await asyncio.gather(locked, single, call, batch)
    entries = host.operate.await_args_list
    assert [entry.args[0] for entry in entries] == [7, 7, 7, 7, 8]
    assert entries[-2].args[1] is entries[-1].args[1]
    for entry in entries:
        snapshot = entry.args[1]
        assert not isinstance(snapshot, Mapping)
        assert token not in repr(snapshot)
        with assert_raises(AttributeError):
            snapshot.operation = "status"


async def check_wait(*, batch: bool) -> None:
    host = AsyncMock(spec=Host)
    release, second, finish = asyncio.Event(), asyncio.Event(), asyncio.Event()
    completed = []

    async def operate(number: int, _: object) -> None:
        if number == NORTH.number:
            await release.wait()
        else:
            second.set()
            await finish.wait()
            completed.append("second")

    host.operate.side_effect = operate
    manager = Manager({"north": host}, concurrency=1)

    async def wait() -> None:
        await manager.wait()
        completed.append("wait")

    async def run() -> None:
        async with manager:
            requests = (
                [manager.batch([NORTH, NEXT], REQUEST)]
                if batch
                else [manager.operate(room, REQUEST) for room in (NORTH, NEXT)]
            )
            jobs = [asyncio.create_task(call, eager_start=True) for call in requests]
            waiter = asyncio.create_task(wait(), eager_start=True)
        completed.append("exit")
        await asyncio.gather(*jobs, waiter)

    task = asyncio.create_task(run(), eager_start=True)
    release.set()
    await second.wait()
    await asyncio.sleep(0)
    finish.set()
    await task
    assert completed[0] == "second", completed


async def check_parallel() -> None:
    north, south = AsyncMock(spec=Host), AsyncMock(spec=Host)
    release, completed = asyncio.Event(), asyncio.Event()

    async def operate(_: int, __: object) -> int:
        await release.wait()
        return north.operate.await_count

    def fail(*_: object) -> None:
        completed.set()
        raise ValueError

    north.operate.side_effect, south.operate.side_effect = operate, fail
    async with Manager({"north": north, "south": south}, concurrency=2) as manager:
        batch = asyncio.create_task(
            manager.batch([NORTH, SOUTH], REQUEST, ordered=False)
        )
        try:
            await completed.wait()
            second = asyncio.create_task(
                manager.operate(NORTH, {"operation": "stop"}), eager_start=True
            )
            third = asyncio.create_task(
                manager.batch([NORTH], {"operation": "start"}), eager_start=True
            )
            assert north.operate.await_count == 1
        finally:
            release.set()
        first, other = await batch
        assert first.room == NORTH
        assert first.value == 1
        assert other.room == SOUTH
        assert other.status == "failed"
        assert await second == 2
        (last,) = await third
        assert last.value == 3


async def check_interrupted(*, cancel: bool) -> None:
    host = AsyncMock(spec=Host)
    started, release, finished = asyncio.Event(), asyncio.Event(), asyncio.Event()

    async def operate(number: int, _: object) -> int:
        if number == NEXT.number:
            started.set()
            await release.wait()
            finished.set()
        return number

    host.operate.side_effect = operate
    manager = Manager({"north": host}, concurrency=1)
    batch = manager.batch(
        [NORTH, NEXT, LAST], REQUEST, ordered=False, timeout=None if cancel else 0.05
    )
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
    for row, submitted in ((results[1], True), (results[2], False)):
        assert row.error is not None
        assert row.error["details"] == {"submitted": submitted}
    (queued,) = await manager.batch([NEXT], REQUEST, timeout=0.01)
    assert queued.status == "not_started"
    release.set()
    await manager.wait()
    assert finished.is_set()
    assert [row.status for row in results] == ["done", "unknown", "not_started"]
    assert host.operate.await_count == 2


async def check_cancel_on_release() -> None:
    host = AsyncMock(spec=Host)
    release = asyncio.Event()

    async def operate(number: int, _: object) -> int:
        await release.wait()
        asyncio.get_running_loop().call_soon(task.cancel)
        return number

    host.operate.side_effect = operate
    async with Manager({"north": host}, concurrency=1) as manager:
        task = asyncio.create_task(
            manager.batch([NORTH, NEXT], REQUEST, ordered=False), eager_start=True
        )
        release.set()
        with assert_raises(BatchCancelled) as raised:
            await task
        assert [row.status for row in raised.value.results] == ["done", "not_started"]
        host.operate.assert_awaited_once()


async def check_exit() -> None:
    host = AsyncMock(spec=Host)
    release, leaving = asyncio.Event(), asyncio.Event()

    async def operate(*_: object) -> None:
        await release.wait()

    async def run() -> None:
        async with Manager({"north": host}) as manager:
            try:
                await manager.batch([NORTH], REQUEST)
            finally:
                leaving.set()

    host.operate.side_effect = operate
    task = asyncio.create_task(run(), eager_start=True)
    task.cancel("first")
    await leaving.wait()
    task.cancel("second")
    await asyncio.sleep(0)
    assert not task.done()
    release.set()
    with assert_raises(BatchCancelled, match="first") as raised:
        await task
    assert raised.value.results[0].status == "unknown"


async def check_export() -> None:
    host = AsyncMock(spec=Host)
    release = asyncio.Event()
    archive = ClusterArchive("room.7z", BytesIO(b"archive"))

    async def capture(*_: object, **__: object) -> ClusterArchive:
        await release.wait()
        return archive

    host.export.side_effect = capture
    host.operate.return_value = {"active": "inactive"}
    async with Manager({"north": host}, concurrency=2) as manager:
        task = asyncio.create_task(
            manager.export(NORTH, stopped=True), eager_start=True
        )
        task.cancel()
        with assert_raises(asyncio.CancelledError):
            await task
        after = asyncio.create_task(manager.status(NORTH), eager_start=True)
        try:
            assert (await manager.status(NEXT))["active"] == "inactive"
            host.operate.assert_awaited_once_with(8, ANY)
        finally:
            release.set()
        assert (await after)["active"] == "inactive"
    assert archive.stream.closed
    host.export.assert_awaited_once_with(
        7, stopped=True, client_compatible=False, compression_level=9
    )


async def main() -> None:
    async with asyncio.timeout(10):
        await check_nodes()
        await check_gentleman_shutdown()
        await check_remote_validation()
        await check_templates(cancel=False)
        await check_templates(cancel=True)
        await check_ordered()
        await check_queue()
        await check_wait(batch=True)
        await check_wait(batch=False)
        await check_parallel()
        await check_interrupted(cancel=True)
        await check_interrupted(cancel=False)
        await check_cancel_on_release()
        await check_exit()
        await check_export()


if __name__ == "__main__":
    asyncio.run(main())

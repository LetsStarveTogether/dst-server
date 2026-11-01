"""Exercise the native host service and installed SDK over loopback mutual TLS."""

import asyncio
import errno
import json
import os
import resource
import socket
import sys
from collections.abc import AsyncGenerator, Awaitable
from contextlib import asynccontextmanager
from functools import partial
from pathlib import Path
from secrets import token_hex
from tempfile import TemporaryDirectory
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import (
    SAVED_WORLD,
    add_saved_world,
    assert_raises,
    run_cli,
    write_executable,
)
from check_catalog_cli import DEFINITION
from check_history import CHAT, END, START, entry, journal_host, uid
from check_host import SYSTEMCTL, spec
from dst_server import (
    DstError,
    LocalHost,
    Manager,
    RemoteHost,
    RoomId,
    RoomSpec,
)
from dst_server.archive import import_cluster
from dst_server.history import HistorySelection
from dst_server.management import GetPublicInfo, GetStatus, Submission
from dst_server.rooms import Catalog

TOKEN = token_hex()
DELAY_STOP = """
if 'stop' in sys.argv:
    import time
    time.sleep(2)
"""


def certificates(directory: Path) -> None:
    def issue(name: str, *options: str) -> None:
        run_cli(
            [
                "openssl",
                "req",
                "-config",
                "/dev/null",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-noenc",
                "-days",
                "1",
                "-subj",
                f"/CN={name}",
                "-keyout",
                f"{name}.key",
                "-out",
                f"{name}.pem",
                "-addext",
                "subjectKeyIdentifier=hash",
                *options,
            ],
            cwd=directory,
            check=True,
        )

    for issuer in ("ca", "other"):
        issue(
            issuer,
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign",
        )
    for name, issuer, usage in (
        ("server", "ca", "serverAuth"),
        ("client", "ca", "clientAuth"),
        ("guest", "other", "clientAuth"),
    ):
        issue(
            name,
            "-CA",
            f"{issuer}.pem",
            "-CAkey",
            f"{issuer}.key",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "authorityKeyIdentifier=keyid:always",
            "-addext",
            f"extendedKeyUsage={usage}",
            "-addext",
            "subjectAltName=DNS:localhost",
        )


async def expect_error(
    operation: Awaitable[object], code: str = "unsupported"
) -> DstError:
    with assert_raises(DstError) as failure:
        await operation
    assert failure.value.code == code, failure.value
    assert TOKEN not in repr((str(failure.value), failure.value.details))
    return failure.value


async def check_access(directory: Path, connect: partial[RemoteHost]) -> RemoteHost:
    room = directory / "rooms/007"
    trace = directory / "systemctl.trace"
    before = trace.read_bytes()
    for rejected in (
        connect(ca=directory / "other.pem"),
        connect(cert=directory / "guest.pem", key=directory / "guest.key"),
        connect(server_name="wrong.invalid"),
    ):
        error = await expect_error(rejected.deploy(7), "transport")
        assert error.details["submitted"] is False
    await expect_error(connect(node="west").deploy(7), "protocol")
    assert not room.exists()

    remote: RemoteHost = connect()
    assert await remote.list_rooms() == []
    await expect_error(remote.get_status(8))
    await expect_error(remote.export(8, stopped=True))
    await expect_error(remote.read_history(HistorySelection((7, 8), START, END)))
    assert not (directory / "journal.args").exists()
    assert trace.read_bytes() == before

    deployed = await remote.deploy(7)
    assert (room / "cluster_token.txt").read_text().strip() == TOKEN
    assert deployed == await remote.get_public_info(7)
    assert deployed.template == "demo"
    assert deployed.to_dict()["schedule"] == [DEFINITION["schedules"][0]["window"]]
    assert deployed.shards["forest"].connect_code is None
    info = await remote.get_public_info(7, "play.example.org")
    master = info.shards["forest"]
    assert master.game_port is not None
    assert master.connect_code == f"c_connect('play.example.org', {master.game_port})"
    (listed,) = await remote.list_rooms()
    assert listed.number == 7
    assert listed.state == "done"
    assert listed.value is not None
    assert listed.value.active == "inactive"
    assert TOKEN not in repr((deployed, info, listed))
    stopped = await remote.gentleman_shutdown(7)
    assert stopped.active == "inactive"
    custom = await remote.gentleman_shutdown(7, "Maintenance in {remaining}s")
    assert custom.active == "inactive"
    assert "--no-block stop" not in trace.read_text()

    before = trace.read_bytes()
    await expect_error(remote.start(7, wait=False, timeout=0.75))
    await expect_error(remote.stop(7, timeout=1201), "invalid")
    await expect_error(remote.gentleman_shutdown(7, delay=1201), "invalid")
    for message in ("", " ", "Maintenance {unknown}", "Maintenance {when"):
        await expect_error(remote.gentleman_shutdown(7, message), "invalid")
    await expect_error(remote.call(7, "pause", {"paused": True}))
    await expect_error(
        remote.call(7, "set_admin", {"userid": "KU_test", "enabled": True})
    )
    assert trace.read_bytes() == before

    error = await expect_error(
        connect(command_timeout=1).stop(7, wait=False), "unknown"
    )
    assert "submitted" not in (error.details or {})
    status = await remote.get_status(7, game=False)
    assert status.active == "inactive"
    assert trace.read_text().count("--no-block stop -- dst-007.service") == 1
    return remote


async def check_history_and_export(remote: RemoteHost, directory: Path) -> None:
    selection = HistorySelection((7,), START, END)
    first = await remote.read_history(selection, page_size=1)
    assert first.has_more
    assert first.records[0].uid == uid(1)
    last = await remote.read_history(selection, checkpoint=first.checkpoint)
    assert not last.has_more
    (chat,) = last.records
    assert chat.uid == uid(2)
    assert chat.event["data"] == CHAT

    add_saved_world(directory / "rooms/007")
    with patch.dict(os.environ, TMPDIR="/dev/null"):
        failure = await expect_error(remote.export(7, stopped=True), "internal")
    assert failure.details is None
    with await remote.export(7, stopped=True) as archive:
        imported = await import_cluster(archive)
        world = "forest/save/session/0123456789ABCDEF/0000000001"
        assert imported.read_file(world) == SAVED_WORLD
        assert imported.config().resolve().token == ""


async def check_accept_recovery(remote: RemoteHost, directory: Path, pid: int) -> None:
    # Exhaust descriptors only on the disposable listener during an accepted job.
    trace = directory / "systemctl.trace"
    command = "--no-block stop -- dst-007.service"
    previous = trace.read_text().count(command)
    async with asyncio.TaskGroup() as group:
        stopped = group.create_task(remote.stop(7, wait=False))
        while trace.read_text().count(command) == previous:  # ruff: ignore[async-busy-wait]
            await asyncio.sleep(0.01)
        assert not stopped.done()
        limits = resource.prlimit(pid, resource.RLIMIT_NOFILE)
        resource.prlimit(pid, resource.RLIMIT_NOFILE, (0, limits[1]))
        try:
            listing = group.create_task(remote.list_rooms())
            await asyncio.sleep(0.2)
        finally:
            resource.prlimit(pid, resource.RLIMIT_NOFILE, limits)
    job = stopped.result()
    assert job == Submission(7, "stop", True)
    assert listing.result()[0].number == 7
    assert trace.read_text().count(command) == previous + 1


async def check_diagnostics(remote: RemoteHost, directory: Path) -> None:
    journal = directory / "journal"
    with journal.open("a") as reader:
        reader.write(f"\nprint({TOKEN!r}, file=sys.stderr)\n")
    page = await remote.read_history(HistorySelection((7,), START, END))
    assert page.diagnostics
    assert TOKEN not in page.diagnostics
    assert str(directory) not in page.reader.executable

    write_executable(directory, "systemctl", f"import sys\nsys.exit({TOKEN!r})")
    (listed,) = await remote.list_rooms()
    assert listed.state == "failed"
    assert listed.error is not None
    assert listed.error.code == "transport"
    assert TOKEN not in repr(listed)
    await expect_error(remote.get_status(7), listed.error.code)


async def check_manager(remote: RemoteHost, directory: Path) -> None:
    local = LocalHost(
        directory / "west",
        directory / "west-units",
        node="west",
        systemctl=directory / "systemctl",
    )
    await local.create(7, spec(7))
    east, west = RoomId("east", 7), RoomId("west", 7)
    async with Manager([remote, local]) as manager:
        await expect_error(
            manager.call(east, "set_admin", {"userid": "KU_test", "enabled": True})
        )
        listed = await manager.list_rooms()
        for room in (east, west):
            group = listed[room.node]
            assert isinstance(group, list), group
            (result,) = group
            assert result.room_id == room
            assert result.state == "done"
            assert result.value is not None
            assert result.value.active == "inactive"
            status = await manager.operate(room, GetStatus(game=False))
            assert status == result.value
        rows = await manager.batch([west, east], GetPublicInfo())
        assert [row.room_id for row in rows] == [west, east]
        for row, template in zip(rows, ("pure_survival", "demo"), strict=True):
            assert row.value is not None
            assert row.value.template == template


def occupied_ports(source: RoomSpec) -> set[int]:
    occupied: set[int] = set()
    for mapping in source.deployment.ports or ():
        with socket.socket(type=socket.SOCK_DGRAM) as probe:
            try:
                probe.bind(("", mapping.host))
            except OSError as cause:
                if cause.errno != errno.EADDRINUSE:
                    raise
                occupied.add(mapping.host)
    return occupied


async def check_lst(directory: Path, remote: RemoteHost, local: LocalHost) -> None:
    source = RoomSpec.from_room(Catalog.lst().fleet_room(1, token=TOKEN))
    occupied = occupied_ports(source)
    unit = directory / "units/dst-001.container"
    if not occupied:
        await remote.deploy(1)
        assert "OTEL_EXPORTER_OTLP_ENDPOINT" in unit.read_text()
        return

    # Existing LST services may own these ports. Neither client may publish.
    trace = directory / "systemctl.trace"
    reloads = trace.read_text().count("daemon-reload")
    with assert_raises(DstError) as raised:
        await local.create(1, source)
    assert any(
        f"UDP host port {port} is already in use" in raised.value.message
        for port in occupied
    )
    await expect_error(remote.deploy(1), "internal")
    assert not unit.exists()
    assert not (local.rooms.path(1) / "cluster_token.txt").exists()
    assert not (local.rooms.path(1) / "cluster.ini").exists()
    assert trace.read_text().count("daemon-reload") == reloads


async def check(directory: Path, executable: Path) -> None:
    certificates(directory)
    (directory / "catalog.json").write_text(json.dumps(DEFINITION))
    (directory / "token").write_text(TOKEN)
    journal_host(
        directory,
        [
            entry(1, "dst.client.authenticated", {"userid": "KU_a"}),
            entry(2, "dst.player.public_chat", CHAT),
        ],
    )
    systemctl = write_executable(directory, "systemctl", SYSTEMCTL + DELAY_STOP)
    root, units = directory / "rooms", directory / "units"
    local = LocalHost(root, units, systemctl=systemctl, port_start=35000)
    await local.create(8, spec(8))
    command = [
        str(executable),
        "--json",
        "host",
        "--root",
        str(root),
        "--quadlet-dir",
        str(units),
        "--systemctl",
        str(systemctl),
        "--journalctl",
        str(directory / "journal"),
        "serve",
        "--bind=127.0.0.1:0",
        "--node=east",
        "--ca=ca.pem",
        "--cert=server.pem",
        "--key=server.key",
        "--allow=list,public_info,status,deploy,export,call.save,history,stop,gentleman_shutdown",
    ]
    credentials = "--token-file=token"
    catalog = "--catalog=catalog.json"
    for options, expected in (
        ([], "--token-file"),
        ([credentials], "--catalog"),
        ([catalog, "--lst", credentials], "--lst"),
        (["--lst"], "--token-file"),
        ([catalog], "--token-file"),
    ):
        failed = run_cli([*command, "--room=7", *options], cwd=directory, timeout=5)
        assert failed.returncode == 2, failed
        assert expected in failed.stderr, failed

    async with serve(directory, *command, "--room=1", credentials, "--lst") as (
        connect,
        _,
    ):
        await check_lst(directory, connect(), local)
    async with serve(directory, *command, "--room=7", credentials, catalog) as (
        connect,
        pid,
    ):
        remote = await check_access(directory, connect)
        await check_accept_recovery(remote, directory, pid)
        assert "OTEL_" not in (units / "dst-007.container").read_text()
        await check_history_and_export(remote, directory)
        await check_manager(remote, directory)
        await check_diagnostics(remote, directory)


@asynccontextmanager
async def serve(
    directory: Path, *command: str
) -> AsyncGenerator[tuple[partial[RemoteHost], int]]:
    service = await asyncio.create_subprocess_exec(
        *command,
        cwd=directory,
        env={"PATH": str(directory)},
        stdout=asyncio.subprocess.PIPE,
    )
    try:
        async with asyncio.timeout(60):
            assert service.stdout is not None
            ready = json.loads(await service.stdout.readline())
            address, port = ready["address"].split(":")
            assert address == "127.0.0.1"
            assert ready["node"] == "east"
            connect = partial(
                RemoteHost,
                node="east",
                host=address,
                port=int(port),
                ca=directory / "ca.pem",
                cert=directory / "client.pem",
                key=directory / "client.key",
                server_name="localhost",
                command_timeout=30,
            )
            yield connect, service.pid
        service.terminate()
        async with asyncio.timeout(5):
            assert await service.wait() == 0
    finally:
        if service.returncode is None:
            service.kill()
            async with asyncio.timeout(5):
                await service.wait()


if __name__ == "__main__":
    with TemporaryDirectory() as temp:
        asyncio.run(check(Path(temp), Path(sys.argv[1]).absolute()))

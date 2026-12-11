"""Exercise direct and stopped Host exports with a real room lock and save."""

import asyncio
import fcntl
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import SAVED_WORLD, add_saved_world, assert_raises, write_executable
from check_host import SYSTEMCTL, spec
from dst_server import DstError, LocalHost
from dst_server.archive import import_cluster

WORLD = "save/session/0123456789ABCDEF/0000000001"


async def check(directory: Path) -> None:
    root, units = directory / "rooms", directory / "units"
    systemctl = write_executable(directory, "systemctl", SYSTEMCTL)
    host = LocalHost(root, units, systemctl=systemctl)
    await host.create(1, spec(1))
    room = host.rooms.path(1)
    add_saved_world(room)
    trace = systemctl.with_suffix(".trace")
    trace.unlink()

    unavailable = LocalHost(root, units, systemctl=directory / "missing")
    lock_path = room / ".dst-room.lock"
    with lock_path.open("rb") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with await unavailable.export(1) as archive:
            assert archive.filename.startswith("DST-001-")
            imported = await import_cluster(archive)
            assert imported.read_file(f"forest/{WORLD}") == SAVED_WORLD
        assert archive.stream.closed
        with assert_raises(DstError):
            await host.export(1, require_stopped=True)
    with assert_raises(DstError):
        await unavailable.export(1, require_stopped=True)
    for level in (0, 10, True):
        with assert_raises(DstError, match="compression_level"):
            await host.export(1, require_stopped=True, compression_level=level)
    assert not trace.exists()

    with (
        await host.export(
            1, require_stopped=True, client_compatible=True, compression_level=1
        ) as archive,
        lock_path.open("rb") as lock,
    ):
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert archive.filename.startswith("DST-Cluster_1-")
        imported = await import_cluster(archive)
        assert imported.read_file(f"Master/{WORLD}") == SAVED_WORLD

    other = directory / "other"
    (other / "001").mkdir(parents=True)
    with assert_raises(DstError, match="must mount the selected room"):
        await LocalHost(other, units, systemctl=systemctl).export(
            1, require_stopped=True
        )
    write_executable(directory, "systemctl", SYSTEMCTL.replace("inactive", "active"))
    with assert_raises(DstError, match="inactive room service"):
        await host.export(1, require_stopped=True)
    assert all(" show " in command for command in trace.read_text().splitlines())


if __name__ == "__main__":
    with TemporaryDirectory() as temporary:
        asyncio.run(check(Path(temporary)))

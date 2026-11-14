"""Exercise LocalHost with disposable rooms and service fixtures."""

# All child programs and credentials below are disposable test fixtures.
# ruff: file-ignore[hardcoded-password-argument, hardcoded-password-string]

import asyncio
import json
import sys
import tempfile
from collections import UserList, deque
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import (
    add_saved_world,
    assert_raises,
    run_cli,
    wait_until,
    write_executable,
)
from dst_server import DstError, LocalHost, Manager, RoomId, RoomSpec
from dst_server.config import ClusterSettings, Policy, WorldgenOverride
from dst_server.logs import JournalQuery
from dst_server.management import (
    BatchCancelled,
    Call,
    Countdown,
    Edit,
    GetStatus,
    HostStatus,
    ModUpdate,
    Restart,
    SetPolicy,
    Stop,
    Submission,
    UnitStatus,
    UpdateMods,
)
from dst_server.rooms import Catalog, Room
from dst_server.saves import Save

SYSTEMCTL = """
import pathlib, sys
path = pathlib.Path(sys.argv[0])
with path.with_suffix('.trace').open('a') as trace:
    trace.write(' '.join(sys.argv[1:]) + '\\n')
if 'show' in sys.argv:
    unit = sys.argv[-1]
    if unit == 'dst-299.service':
        print('fixture service failure', file=sys.stderr)
        sys.exit(1)
    print(f'Id={unit}\\nLoadState=loaded\\nActiveState=inactive\\n'
          'SubState=dead\\nJob=0\\nResult=success')
"""

COMPLETE_MODS = """
if 'start' in sys.argv and sys.argv[-1] == 'dst-002.service':
    import json
    control = path.parent / 'rooms/002/.dst-server.json'
    state = json.loads(control.read_text())
    del state['policy_state']['mods']
    control.write_text(json.dumps(state))
"""

JOURNAL = """
import json, os, sys, time
unit, = (arg.split('=', 1)[1] for arg in sys.argv
         if arg.startswith(('--unit=', '--user-unit=')))
def emit(cursor, message, **fields):
    print(json.dumps({'__CURSOR': cursor, '__REALTIME_TIMESTAMP': '1000000',
                      'MESSAGE': message, **fields}), flush=True)
if f'--user-unit={unit}' in sys.argv:
    emit('agent', 'Agent stdout', _SYSTEMD_UNIT=f'user@{os.getuid()}.service',
         _SYSTEMD_USER_UNIT=unit, _UID=str(os.geteuid()))
else:
    # The Agent writes to user-1000.journal and PID 1 writes to system.journal.
    if '--system' not in sys.argv:
        emit('agent', 'Agent stdout', _SYSTEMD_UNIT=unit, _UID='1000')
    emit('manager', 'Started room', _SYSTEMD_UNIT='init.scope', UNIT=unit, _UID='0')
if '--follow' in sys.argv:
    time.sleep(60)
"""


def definition(number: int) -> Room:
    return Room(
        number=number,
        template="pure_survival",
        cluster=Catalog.lst().build_template(
            "pure_survival",
            number=number,
            token="host-fixture-token",
            cluster_key="host-fixture-key",
        ),
    )


def spec(number: int) -> RoomSpec:
    return RoomSpec.from_room(definition(number))


async def check_offline_recovery(host: LocalHost, root: Path) -> None:
    control_path = root / "001/.dst-server.json"
    control = json.loads(control_path.read_text())

    def snapshot(number: int) -> dict:
        return {
            "session_id": "SESSION",
            "snapshot_id": number,
            "world_file": f"session/SESSION/{number:010}",
        }

    plan = {
        "original": snapshot(2),
        "target": snapshot(1),
        "before": "ab" * 32,
        "after": "cd" * 32,
    }
    target = {"snapshot_id": 1, "shards": {"Master": plan}}
    control["recovery"] = {"phase": "pinned", "target": target}
    control_path.write_text(json.dumps(control))
    pinned = (await host.get_status(1)).recovery
    assert pinned
    assert pinned.target
    assert pinned.target.shards["Master"].original.snapshot_id == 2
    assert pinned.target.to_dict() == target
    control["recovery"] = {"phase": "used", "shards": ["Master"]}
    control_path.write_text(json.dumps(control))
    offline = await host.get_status(1)
    assert offline.game is None
    assert offline.recovery is not None
    assert offline.recovery.phase == "used"
    assert offline.recovery.shards == ["Master"]


async def check_journal(host: LocalHost, *, user: bool) -> None:
    assert host.user == user
    logs = await host.journal([1], JournalQuery(limit=2))
    messages = [record.message for record in logs.records]
    assert messages == (["Agent stdout"] if user else ["Agent stdout", "Started room"])
    assert logs.records[0].emitting_unit(user=user) == "dst-001.service"
    if not user:
        assert logs.records[1].unit == "dst-001.service"
        assert logs.records[1].emitting_unit() == "init.scope"
    async with host.follow_journal([1]) as stream:
        record = await anext(stream)
        assert record.unit == "dst-001.service"
        assert record.message == "Agent stdout"


async def check_permissions(host: LocalHost, root: Path) -> None:
    assert await host.set_admin(1, "KU_test_user", enabled=True) is None
    blocklist = root / "001/blocklist.txt"
    native_ban = b"KU_banned\xba\xba1790989763\xba\xbaRoom \xff\xba\n"
    blocklist.write_bytes(native_ban)
    await host.patch_config(1, ClusterSettings(cluster_name="Updated name"))
    assert blocklist.read_bytes() == native_ban
    assert await host.get_blocklist(1) == ["KU_banned"]
    assert await host.is_blocked(1, "KU_banned")
    assert not await host.is_blocked(1, "KU_absent")
    assert await host.ban(1, "KU_second") is None
    assert await host.get_blocklist(1) == ["KU_banned", "KU_second"]
    assert blocklist.read_bytes() == native_ban + b"KU_second\n"
    assert await host.ban(1, "KU_banned") is None
    assert blocklist.read_bytes() == native_ban + b"KU_second\n"
    assert (await host.get_permissions(1)).adminlist == ["KU_test_user"]
    assert await host.is_admin(1, "KU_test_user")
    assert await host.set_admin(1, "KU_test_user", enabled=False) is None
    assert not await host.is_admin(1, "KU_test_user")
    assert await host.unban(1, "KU_banned") is None
    assert await host.unban(1, "KU_banned") is None
    assert not await host.is_blocked(1, "KU_banned")


async def check_policy(host: LocalHost) -> None:
    assert await host.batch([], SetPolicy(Policy())) == []
    with assert_raises(DstError, match="policy"):
        await host.batch([], SetPolicy(ClusterSettings()))  # ty: ignore[invalid-argument-type]
    changes = [("/policy", ClusterSettings())]
    with assert_raises(DstError, match="Policy"):
        await host.edit_fields(1, changes)
    with assert_raises(DstError, match="Policy"):
        await host.batch([], Edit(changes))
    with assert_raises(DstError, match="Policy"):
        await host.call(1, "edit_configuration", {"changes": changes})
    with assert_raises(DstError, match="ClusterConfig"):
        await host.call(1, "configure", {"configuration": Policy()})
    with assert_raises(DstError, match="policy"):
        await host.batch([], Call("set_policy", {"policy": ClusterSettings()}))
    notice: Countdown = {"template": "Update", "parameters": {"policy": "scheduled"}}
    assert await host.batch([], UpdateMods(notice=notice)) == []


async def check_edits(host: LocalHost) -> None:
    request = Edit(
        changes=deque([("/policy/timezone", "UTC")]),
        unset=UserList(["/template"]),
    )
    (entry,) = await host.batch([1], request)
    assert entry.state == "done"
    assert entry.value is None
    info = await host.get_public_info(1)
    assert (info.template, info.timezone) == (None, "UTC")

    restore = Edit(
        changes=UserList([("/template", "pure_survival")]),
        unset=deque(["/policy/timezone"]),
    )
    async with Manager([host]) as manager:
        (row,) = await manager.batch([RoomId("local", 1)], restore)
    assert row.state == "done"
    assert row.value is None
    info = await host.get_public_info(1)
    assert (info.template, info.timezone) == ("pure_survival", "local")


async def check_lifecycle(host: LocalHost, root: Path, systemctl: Path) -> None:
    statuses = await host.batch([2, 299, 1], GetStatus(game=False))
    assert [entry.number for entry in statuses] == [2, 299, 1]
    assert [entry.state for entry in statuses] == ["done", "failed", "done"]
    statuses = await host.list_rooms()
    assert [entry.number for entry in statuses] == [1, 2]
    for entry in statuses:
        status = entry.value
        assert isinstance(status, HostStatus)
        assert status.active == "inactive"
        (unit,) = status.units.values()
        assert isinstance(unit, UnitStatus)
        assert unit.name in status.units
        assert unit.active == status.active
    host.rooms.save(definition(299))
    assert host.rooms.numbers() == [1, 2, 299]
    statuses = await host.list_rooms()
    assert [entry.number for entry in statuses] == [1, 2]
    assert (await host.get_status(1)).active == "inactive"
    await check_offline_recovery(host, root)

    trace = systemctl.with_suffix(".trace")
    before = trace.read_bytes()
    for numbers in ([1, 1], [300], [True]):
        with assert_raises(DstError, message="invalid batch was accepted"):
            await host.batch(numbers, Stop(wait=False))
    with assert_raises(DstError) as unsupported:
        await host.batch([1, 2], Call("world"))
    assert unsupported.value.code == "unsupported"
    with assert_raises(DstError) as invalid:
        await host.announce(1, "notice", count=1000, interval=1e18)
    assert invalid.value.code == "invalid"
    assert invalid.value.details == {"field": "completion_timeout"}
    assert trace.read_bytes() == before

    second = write_executable(systemctl.parent, "other-systemctl", SYSTEMCTL)
    other = LocalHost(root, root.parent / "units", node="other", systemctl=second)
    async with Manager([host, other]) as manager:
        targets = [RoomId(node, n) for node in (host.node, other.node) for n in (1, 2)]
        rows = await manager.batch(targets, Restart(wait=False), concurrency=4)
        assert all(row.value == Submission(row.number, "restart", True) for row in rows)
    assert (
        trace.read_bytes().count(b"daemon-reload") == before.count(b"daemon-reload") + 1
    )
    assert second.with_suffix(".trace").read_text().count("daemon-reload") == 1

    submitted = await host.start(1, wait=False)
    assert submitted == Submission(1, "start", True)
    restarted = await host.restart(1, wait=False)
    assert restarted.action == "restart"
    stopped = await host.stop(1)
    assert stopped.active == "inactive"
    commands = trace.read_text(encoding="utf-8")
    for action in ("start", "restart", "stop"):
        assert f"--no-block {action} -- dst-001.service" in commands
    notice: Countdown = {
        "template": "Updating {count} mods",
        "parameters": {"count": 2},
    }
    update = await host.update_mods(2, notice=notice)
    assert update == ModUpdate(restarted=False, verification_pending=False)


async def check_provision(directory: Path) -> None:
    await asyncio.to_thread(directory.mkdir)
    systemctl = write_executable(directory, "systemctl", SYSTEMCTL)
    root, units = directory / "rooms", directory / "units"
    trace = systemctl.with_suffix(".trace")
    blocked = LocalHost(root, units, systemctl=systemctl, batch_timeout=0)
    source_config = Save.from_files(definition(8).cluster.to_files())
    async with Manager([blocked]) as manager:
        (queued,) = await manager.provision("local", {8: source_config})
        assert queued.state == "not_started"
        assert queued.submitted is False
        assert not trace.exists()
        assert not blocked.rooms.path(8).exists()

    host = LocalHost(root, units, systemctl=systemctl, deployment=spec)
    await check_cancelled_deploy(host, systemctl)
    source = host.rooms.path(8)
    add_saved_world(source)
    trace.unlink()
    ready, duplicate, skipped = await host.provision({
        7: source,
        8: spec(8),
        9: spec(9),
    })
    assert ready.state == "done"
    assert ready.submitted
    assert duplicate.state == "failed"
    assert skipped.state == "not_started"
    assert skipped.submitted is False
    assert trace.read_text().count("daemon-reload") == 1
    assert host.rooms.numbers() == [7, 8]
    assert not (host.rooms.path(7) / "forest/save").exists()
    assert (await host.get_config(7)).token == "host-fixture-token"
    await host.replace_config(7, await Save.open(source))
    await check_world_presets(host)
    write_executable(
        directory,
        "systemctl",
        SYSTEMCTL
        + """
if "daemon-reload" in sys.argv:
    sys.exit("fixture reload failure")
""",
    )
    async with Manager([host]) as manager:
        failed, duplicate, skipped = await manager.provision(
            "local", {9: spec(9), 8: spec(8), 10: spec(10)}
        )
    assert failed.state == "failed"
    assert failed.error
    assert failed.error.details == {
        "applied": True,
        "number": 9,
        "stage": "daemon_reload",
    }
    assert failed.submitted
    assert duplicate.state == "failed"
    assert skipped.state == "not_started"
    assert host.rooms.numbers() == [7, 8, 9]
    await check_provision_cancelled(host, systemctl)


async def check_world_presets(host: LocalHost) -> None:
    custom = definition(9).cluster
    world = WorldgenOverride(enabled=True, settings_preset="CUSTOM_WEST")
    custom.shards["forest"].world = world
    with assert_raises(DstError, match="CUSTOM_WEST.wsp"):
        await host.create(9, custom)
    assert not host.rooms.path(9).exists()
    before = await host.get_config(7)
    assert before.token == "host-fixture-token"
    with assert_raises(DstError, match="CUSTOM_WEST.wsp"):
        await host.replace_config(7, custom)
    assert await host.get_config(7) == before
    world.enabled = False
    await host.replace_config(7, custom)
    preset = host.rooms.path(7) / "forest/save/world_presets/CUSTOM_WEST.wsp"
    preset.parent.mkdir(parents=True, exist_ok=True)
    preset.write_text(
        'return {baseid="SURVIVAL_TOGETHER",name="West",desc="",overrides={}}'
    )
    world.enabled = True
    updated = await host.replace_config(7, custom)
    saved = updated.shards["forest"].world
    assert isinstance(saved, WorldgenOverride)
    assert saved.enabled
    assert saved.settings_preset == "CUSTOM_WEST"


async def check_cancelled_deploy(host: LocalHost, systemctl: Path) -> None:
    write_executable(
        systemctl.parent,
        "systemctl",
        SYSTEMCTL
        + """
if "daemon-reload" in sys.argv:
    import time
    path.with_suffix(".reloading").touch()
    while path.with_suffix(".reloading").exists():
        time.sleep(0.01)
""",
    )
    pending = systemctl.with_suffix(".reloading")
    task = asyncio.create_task(host.deploy(8))
    try:
        await asyncio.to_thread(wait_until, pending.exists)
        task.cancel()
        with assert_raises(asyncio.CancelledError):
            await task
        with assert_raises(TimeoutError):
            await asyncio.wait_for(host.wait(), 0.02)
        (blocked,) = await host.batch([8], GetStatus(), timeout=0.02)
        assert blocked.state == "not_started"
    finally:
        pending.unlink(missing_ok=True)
        await host.wait()
        write_executable(systemctl.parent, "systemctl", SYSTEMCTL)


async def check_provision_cancelled(host: LocalHost, systemctl: Path) -> None:
    write_executable(
        systemctl.parent,
        "systemctl",
        SYSTEMCTL
        + """
if "show" in sys.argv and sys.argv[-1] == "dst-011.service":
    import time
    path.with_suffix(".creating").touch()
    time.sleep(10)
""",
    )
    trace = systemctl.with_suffix(".trace")
    before = trace.read_text().count("daemon-reload")
    async with asyncio.timeout(5):
        batch = asyncio.create_task(host.provision({n: spec(n) for n in (10, 11, 12)}))
        await asyncio.to_thread(wait_until, systemctl.with_suffix(".creating").exists)
        batch.cancel()
        with assert_raises(BatchCancelled) as raised:
            await batch
    done, pending, queued = raised.value.results
    assert done.state == "done"
    assert done.value is not None
    assert done.value.cluster.token == "host-fixture-token"
    assert pending.state == "unknown"
    assert pending.submitted is None
    assert queued.state == "not_started"
    assert queued.submitted is False
    assert trace.read_text().count("daemon-reload") == before + 1
    assert host.rooms.numbers() == [7, 8, 9, 10]


async def check_acceptance(host: LocalHost, systemctl: Path) -> None:
    # Wait until the command was accepted and the host is polling for completion.
    write_executable(
        systemctl.parent,
        "systemctl",
        SYSTEMCTL
        + """
if "stop" in sys.argv:
    path.with_suffix(".submitted").touch()
if "show" in sys.argv and path.with_suffix(".submitted").exists():
    import time
    path.with_suffix(".polling").touch()
    while path.with_suffix(".submitted").exists():
        time.sleep(0.01)
""",
    )
    batch = asyncio.create_task(host.batch([1, 2], Stop()))
    try:
        await asyncio.to_thread(wait_until, systemctl.with_suffix(".polling").exists)
        batch.cancel()
        with assert_raises(BatchCancelled) as raised:
            await batch
        pending, queued = raised.value.results
        assert pending.state == "unknown"
        assert pending.submitted is True
        assert queued.state == "not_started"
        assert queued.submitted is False
        (blocked,) = await host.batch([1], GetStatus(), timeout=0.02)
        assert blocked.state == "not_started"
        settings = ClusterSettings(cluster_name="Queued name")
        patch = asyncio.create_task(host.patch_config(1, settings), eager_start=True)
        settings.cluster_name = "Later name"
    finally:
        systemctl.with_suffix(".submitted").unlink(missing_ok=True)
        await host.wait()
        write_executable(systemctl.parent, "systemctl", SYSTEMCTL)
    await patch
    assert (await host.get_config(1)).settings.cluster_name == "Queued name"


async def check(directory: Path) -> tuple[Path, Path, Path]:
    await check_provision(directory / "provision")
    root, units = directory / "rooms", directory / "units"
    systemctl = write_executable(directory, "systemctl", SYSTEMCTL + COMPLETE_MODS)
    journalctl = write_executable(directory, "journalctl", JOURNAL)
    async with LocalHost(
        root, units, systemctl=systemctl, journalctl=journalctl
    ) as host:
        await check_policy(host)
        created = await host.create(1, spec(1))
        assert created.template == "pure_survival"
        assert host.rooms.numbers() == [1]
        assert host.units(1) == ["dst-001.service"]
        assert "host-fixture-token" not in repr(created)
        assert created.cluster.token == "host-fixture-token"

        result = await host.edit_fields(
            1, deque([("/cluster/settings/cluster_name", "Native host room")])
        )
        assert result is None
        updated = await host.get_room(1)
        assert updated.get("/cluster/settings/cluster_name") == "Native host room"
        assert updated.get("/cluster/token") != "host-fixture-token"
        assert (await host.get_config(1)).token == "host-fixture-token"

        before = (root / "001/cluster.ini").read_bytes()
        with assert_raises(DstError, message="invalid configuration was accepted"):
            await host.edit_fields(1, [("/cluster/settings/max_players", 0)])
        assert (root / "001/cluster.ini").read_bytes() == before

        await check_edits(host)
        await check_permissions(host, root)

        outcomes = await host.provision({1: spec(1), 2: spec(2)}, stop_on_error=False)
        assert [entry.number for entry in outcomes] == [1, 2]
        duplicate, provisioned = outcomes
        assert duplicate.error
        assert duplicate.error.code == "invalid"
        assert duplicate.error.message == "room already exists"
        assert provisioned.value
        assert provisioned.value.cluster.token == "host-fixture-token"
        assert "host-fixture-token" not in json.dumps([
            row.to_dict() for row in outcomes
        ])
        assert host.rooms.numbers() == [1, 2]

        await check_lifecycle(host, root, systemctl)
        await check_acceptance(host, systemctl)
        await check_journal(host, user=False)
        await check_journal(
            LocalHost(root, units, journalctl=journalctl, user=True), user=True
        )
        report = await host.diagnose(1)
        assert report.logs is not None
        assert report.logs.records[0].fields["MESSAGE"] == "Agent stdout"

        for invalid in ([], False, 0, ""):
            with assert_raises(DstError, match="arguments must be an object"):
                await host.call(1, "status", invalid)  # ty: ignore[invalid-argument-type]
        with assert_raises(
            DstError, message="missing Agent connection succeeded"
        ) as raised:
            await host.call(1, "status")
        assert raised.value.code

    return root, units, systemctl


def main() -> None:
    with tempfile.TemporaryDirectory() as temporary:
        root, units, systemctl = asyncio.run(check(Path(temporary)))
        command = [
            sys.executable,
            "-I",
            "-m",
            "dst_server",
            "--json",
            "host",
            "--root",
            str(root),
            "--quadlet-dir",
            str(units),
            "--systemctl",
            str(systemctl),
        ]
        result = run_cli([*command, "status", "--room", "1,299", "--service-only"])
        assert result.returncode == 1, result.stderr
        assert [entry["result"]["ok"] for entry in json.loads(result.stdout)] == [
            True,
            False,
        ]
        damaged = root / "002" / "cluster.ini"
        original_ini = damaged.read_bytes()
        damaged.unlink()
        damaged.mkdir()
        (units / "dst-298.container").write_text("[Container]\nImage=fixture\n")
        override = units / "dst-002.container.d" / "name.conf"
        override.parent.mkdir()
        override.write_text("[Container]\nServiceName=PRIVATE_VALUE\n")
        host = LocalHost(root, units, systemctl=systemctl)
        assert host.is_managed(2)
        assert not host.is_managed(298)
        for arguments in (["list"], ["status", "--all", "--service-only"]):
            result = run_cli([*command, *arguments], check=True)
            listed = json.loads(result.stdout)
            assert [entry["number"] for entry in listed] == [1, 2]
            assert all(entry["result"]["ok"] for entry in listed)
            damaged_status = listed[1]["result"]["value"]
            assert damaged_status["configuration_error"] == (
                f"drop-in overrides Container.ServiceName: {override}"
            )
            assert "PRIVATE_VALUE" not in result.stdout
            assert listed[0]["result"]["value"]["recovery"] == {
                "phase": "used",
                "shards": ["Master"],
            }
        assert asyncio.run(host.get_status(2, game=False)) == HostStatus.from_dict(
            damaged_status
        )
        result = run_cli([*command, "stop", "--all", "--no-wait"])
        assert result.returncode == 1
        assert [
            (row["number"], row["result"]["ok"]) for row in json.loads(result.stdout)
        ] == [(1, True), (2, False)]
        override.unlink()
        damaged.rmdir()
        damaged.write_bytes(original_ini)
        mod_config = root / "002" / "forest" / "modoverrides.lua"
        mod_config.write_text("PRIVATE_VALUE has invalid syntax")
        problem = asyncio.run(host.get_status(2, game=False)).configuration_error
        assert problem is not None
        assert str(mod_config) in problem
        assert "PRIVATE_VALUE" not in problem
        result = run_cli([*command, "stop", "--all", "--no-wait"], check=True)
        assert [entry["number"] for entry in json.loads(result.stdout)] == [1, 2]
        trace = systemctl.with_suffix(".trace").read_bytes()
        command[command.index(str(root))] = str(root.with_name("other-rooms"))
        result = run_cli([*command, "stop", "--all", "--no-wait"])
        assert result.returncode == 1
        assert systemctl.with_suffix(".trace").read_bytes() == trace
        command[command.index(str(units))] = str(units.with_name("other-units"))
        result = run_cli([*command, "stop", "--room", "1", "--no-wait"])
        assert result.returncode == 1
        assert "no managed Quadlet" in result.stdout
        assert systemctl.with_suffix(".trace").read_bytes() == trace


if __name__ == "__main__":
    main()

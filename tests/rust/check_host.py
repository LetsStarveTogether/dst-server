"""Exercise the installed native Host with disposable rooms and service fixtures."""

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
    assert_raises,
    run_cli,
    write_executable,
)
from dst_server import DstError, Manager, RoomId
from dst_server.host import Host
from dst_server.logs import JournalQuery
from dst_server.management import (
    Countdown,
    EditOperation,
    HostStatus,
    RoomDefinition,
    UnitStatus,
)
from dst_server.settings import ClusterSettings, Policy, Room, build_template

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
    return Room({
        "number": number,
        "template": "pure_survival",
        "cluster": build_template(
            "pure_survival",
            number=number,
            token="host-fixture-token",
            cluster_key="host-fixture-key",
        ).dump(secrets=True),
    })


async def check_offline_failure(host: Host, root: Path) -> None:
    failure = {
        "attempt_id": "interrupted-attempt",
        "cause": "agent_interrupted",
        "trigger": {
            "kind": "agent_interrupted",
            "stage": "unknown",
            "code": None,
            "operation_id": None,
            "observed_at_ms": 100,
            "force_requested": False,
        },
        "shards": {},
        "complete": False,
        "classification": {"kind": "retryable"},
        "catalog_error": None,
        "decision": {
            "action": "stay_closed",
            "reason": "current_retries_exhausted",
        },
        "restarts_used": 2,
        "recovery_attempt_id": "last-retry",
        "result": "interrupted",
    }
    control_path = root / "001/.dst-server.json"
    control = json.loads(control_path.read_text())
    control["recovery"] = {
        "restarts_used": 2,
        "closed": "current_retries_exhausted",
        "last_failure": failure,
    }
    control_path.write_text(json.dumps(control))
    offline = await host.status(1)
    assert offline["game"] is None
    assert offline["recovery"] is not None
    assert offline["recovery"]["last_failure"] == failure


async def check_journal(host: Host, *, user: bool) -> None:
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


async def check_permissions(host: Host, root: Path) -> None:
    assert await host.set_admin(1, "KU_test_user", enabled=True) is None
    blocklist = root / "001/blocklist.txt"
    native_ban = b"KU_banned\xba\xba1790989763\xba\xbaRoom \xff\xba\n"
    blocklist.write_bytes(native_ban)
    await host.edit_fields(1, [("/cluster/settings/cluster_name", "Updated name")])
    assert blocklist.read_bytes() == native_ban
    assert await host.blocklist(1) == ["KU_banned"]
    assert await host.is_blocked(1, "KU_banned")
    assert not await host.is_blocked(1, "KU_absent")
    assert await host.ban(1, "KU_second") is None
    assert await host.blocklist(1) == ["KU_banned", "KU_second"]
    assert blocklist.read_bytes() == native_ban + b"KU_second\n"
    assert await host.ban(1, "KU_banned") is None
    assert blocklist.read_bytes() == native_ban + b"KU_second\n"
    assert (await host.read_permissions(1))["adminlist"] == ["KU_test_user"]
    assert await host.is_admin(1, "KU_test_user")
    assert await host.set_admin(1, "KU_test_user", enabled=False) is None
    assert not await host.is_admin(1, "KU_test_user")
    assert await host.unban(1, "KU_banned") is None
    assert await host.unban(1, "KU_banned") is None
    assert not await host.is_blocked(1, "KU_banned")


async def check_policy(host: Host) -> None:
    for policy in ({}, frozendict(), Policy()):
        assert await host.batch([], {"operation": "set_policy", "policy": policy}) == []
    with assert_raises(ValueError, match="policy"):
        await host.batch([], {"operation": "set_policy", "policy": ClusterSettings()})
    changes = [("/policy", ClusterSettings())]
    with assert_raises(ValueError, match="Policy"):
        await host.edit_fields(1, changes)
    with assert_raises(ValueError, match="Policy"):
        await host.batch([], {"operation": "edit", "changes": changes})
    with assert_raises(ValueError, match="Policy"):
        await host.call(1, "edit_configuration", {"changes": changes})
    with assert_raises(ValueError, match="ClusterConfig"):
        await host.call(1, "configure", {"configuration": Policy()})
    with assert_raises(ValueError, match="policy"):
        await host.batch(
            [],
            {
                "operation": "call",
                "request": {
                    "method": "set_policy",
                    "arguments": {"policy": ClusterSettings()},
                },
            },
        )
    notice: Countdown = {"template": "Update", "parameters": {"policy": "scheduled"}}
    assert await host.batch([], {"operation": "update_mods", "notice": notice}) == []


async def check_edits(host: Host) -> None:
    request: EditOperation = {
        "operation": "edit",
        "changes": deque([("/policy/timezone", "UTC")]),
        "unset": UserList(["/template"]),
    }
    (entry,) = await host.batch([1], request)
    result = entry["result"]
    assert result["ok"]
    assert result["value"]["template"] is None
    assert result["value"]["policy"]["timezone"] == "UTC"

    restore: EditOperation = {
        "operation": "edit",
        "changes": UserList([("/template", "pure_survival")]),
        "unset": deque(["/policy/timezone"]),
    }
    async with Manager({"local": host}) as manager:
        (row,) = await manager.batch([RoomId("local", 1)], restore)
    assert row.status == "done"
    assert row.value is not None
    assert row.value["template"] == "pure_survival"
    assert row.value["policy"]["timezone"] == "local"


async def check_lifecycle(host: Host, root: Path, systemctl: Path) -> None:
    statuses = await host.batch([2, 299, 1], {"operation": "status", "game": False})
    assert [entry["number"] for entry in statuses] == [2, 299, 1]
    assert [entry["result"]["ok"] for entry in statuses] == [True, False, True]
    statuses = await host.list()
    assert [entry["number"] for entry in statuses] == [1, 2]
    for entry in statuses:
        result = entry["result"]
        assert result["ok"]
        status = result["value"]
        assert status.keys() == HostStatus.__required_keys__
        assert status["active"] == "inactive"
        (unit,) = status["units"].values()
        assert unit.keys() == UnitStatus.__required_keys__
        assert unit["name"] in status["units"]
        assert unit["active"] == status["active"]
    host.rooms.save(definition(299))
    assert host.rooms.numbers() == [1, 2, 299]
    statuses = await host.list()
    assert [entry["number"] for entry in statuses] == [1, 2]
    assert (await host.status(1))["active"] == "inactive"
    await check_offline_failure(host, root)

    trace = systemctl.with_suffix(".trace")
    before = trace.read_bytes()
    for numbers in ([1, 1], [300], [True]):
        with assert_raises(ValueError, message="invalid batch was accepted"):
            await host.batch(numbers, {"operation": "stop", "wait": False})
    with assert_raises(DstError) as unsupported:
        await host.batch([1, 2], {"operation": "call", "request": {"method": "world"}})
    assert unsupported.value.code == "unsupported"
    with assert_raises(DstError) as invalid:
        await host.announce(1, "notice", count=1000, interval=1e18)
    assert invalid.value.code == "invalid"
    assert invalid.value.details == {"field": "completion_timeout"}
    assert trace.read_bytes() == before

    submitted = await host.start(1, wait=False)
    assert submitted == {"number": 1, "action": "start", "waiting": True}
    restarted = await host.restart(1, wait=False)
    assert restarted["action"] == "restart"
    stopped = await host.stop(1)
    assert stopped["active"] == "inactive"
    commands = trace.read_text(encoding="utf-8")
    for action in ("start", "restart", "stop"):
        assert f"--no-block {action} -- dst-001.service" in commands
    notice: Countdown = {
        "template": "Updating {count} mods",
        "parameters": {"count": 2},
    }
    update = await host.update_mods(2, notice=notice)
    assert update == {"restarted": False, "verification_pending": False}


async def check(directory: Path) -> tuple[Path, Path, Path]:
    root, units = directory / "rooms", directory / "units"
    systemctl = write_executable(directory, "systemctl", SYSTEMCTL + COMPLETE_MODS)
    journalctl = write_executable(directory, "journalctl", JOURNAL)
    async with Host(root, units, systemctl=systemctl, journalctl=journalctl) as host:
        await check_policy(host)
        created = await host.create(definition(1))
        assert created.number == 1
        assert host.rooms.numbers() == [1]
        assert host.units(1) == ["dst-001.service"]
        assert "host-fixture-token" not in repr(created)
        assert created.dump(secrets=True)["cluster"]["token"] == "host-fixture-token"

        updated = await host.edit_fields(
            1, deque([("/cluster/settings/cluster_name", "Native host room")])
        )
        assert updated.get("/cluster/settings/cluster_name") == "Native host room"
        assert (await host.load(1)).get("/cluster/token") != "host-fixture-token"
        assert (await host.load(1)).dump(secrets=True)["cluster"]["token"] == (
            "host-fixture-token"
        )

        before = (root / "001/cluster.ini").read_bytes()
        with assert_raises(ValueError, message="invalid configuration was accepted"):
            await host.edit_fields(1, [("/cluster/settings/max_players", 0)])
        assert (root / "001/cluster.ini").read_bytes() == before

        await check_edits(host)
        await check_permissions(host, root)

        outcomes = await host.provision([definition(1), definition(2)])
        assert [entry["number"] for entry in outcomes] == [1, 2]
        duplicate, provisioned = (entry["result"] for entry in outcomes)
        assert not duplicate["ok"]
        assert duplicate["error"] == {
            "code": "invalid",
            "message": "room already exists",
        }
        assert provisioned["ok"]
        assert provisioned["value"].keys() == RoomDefinition.__required_keys__
        assert provisioned["value"]["number"] == 2
        assert "host-fixture-token" not in json.dumps(outcomes)
        assert host.rooms.numbers() == [1, 2]

        await check_lifecycle(host, root, systemctl)
        await check_journal(host, user=False)
        await check_journal(
            Host(root, units, journalctl=journalctl, user=True), user=True
        )
        report = await host.diagnose(1)
        assert "logs" in report
        assert report["logs"]["records"][0]["fields"]["MESSAGE"] == "Agent stdout"

        for invalid in ([], False, 0, ""):
            with assert_raises(ValueError, match="arguments must be an object"):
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
        host = Host(root, units, systemctl=systemctl)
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
            assert (
                listed[0]["result"]["value"]["recovery"]["last_failure"]["cause"]
                == "agent_interrupted"
            )
        assert asyncio.run(host.status(2, game=False)) == damaged_status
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
        problem = asyncio.run(host.status(2, game=False))["configuration_error"]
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

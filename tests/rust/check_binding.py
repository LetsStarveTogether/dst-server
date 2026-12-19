"""Run with the isolated wheel interpreter, rpc_fixture and optional native CLI."""

# Trusted executable paths are passed separately; checks run without pytest.
# Polling observes state owned by the separate native fixture process.
# ruff: file-ignore[suspicious-subprocess-import, subprocess-without-shell-equals-true, print, pytest-assert-in-except, async-busy-wait]

import asyncio
import fcntl
import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import termios
from collections.abc import Mapping
from itertools import product
from pathlib import Path
from secrets import token_hex

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import (
    assert_raises,
    log_executable,
    run_cli,
    wait_until,
    write_executable,
)
from check_client import check_rpc, check_scopes
from check_host import SYSTEMCTL, spec
from check_logs_cli import JOURNAL, reaped
from check_maps_cli import write_room
from check_structured_logs import check_live_socket
from consumer import check_consumer
from dst_server import (
    AgentClient,
    ClusterConfig,
    DstError,
    LocalHost,
    Manager,
    RoomId,
)
from dst_server.client import describe
from dst_server.config import ClusterSettings, Policy
from dst_server.events import SubscriptionBatch
from dst_server.management import Call
from dst_server.saves import Save


async def fixture_state(client: AgentClient) -> dict:
    return await client.call("runtime", shard="Surface")


async def check_subscription(client: AgentClient, socket: str) -> None:
    baseline = len(await asyncio.to_thread(os.listdir, "/proc/self/fd"))
    stream = await (await AgentClient.connect(socket)).subscribe("events")
    observed = await fixture_state(client)
    assert await anext(stream) == SubscriptionBatch([observed], dropped=0, closed=False)
    waiting = asyncio.create_task(stream.next())
    await asyncio.sleep(0)
    await stream.close()
    try:
        assert (await waiting).closed
    except DstError as error:
        # Rust may accept close before the new Python task submits its read.
        assert error.code == "transport"
    while len(await asyncio.to_thread(os.listdir, "/proc/self/fd")) > baseline:
        await asyncio.sleep(0.01)

    stream = await client.subscribe("events")
    await client.close()
    with assert_raises(
        DstError, message="explicitly closed connection still served a subscription"
    ) as raised:
        await stream.next()
    assert raised.value.code == "transport"
    await stream.close()


async def observed_arguments(
    client: AgentClient, method: str, arguments: Mapping[str, object], expected: object
) -> dict:
    async with client.subscribe("events") as stream:
        reply = await client.call(method, arguments)
        assert reply == expected
        [request] = (await stream.next()).records
        assert request["method"] == method
        return request["arguments"]


async def check_configuration(client: AgentClient, host: LocalHost) -> None:
    huge = 2**100 + 1
    payload = {
        "integers": [huge, -huge],
        "float": 1e100,
        "empty": [None, {}, []],
    }
    target = "/cluster/shards/Surface/mods/entries/local/configuration_options"
    arguments = {"changes": [[target, payload]], "unset": []}
    configured = {"changed": [], "policy_changed": False}
    edits = await observed_arguments(
        client, "edit_configuration", arguments, configured
    )
    assert edits == arguments
    options = edits["changes"][0][1]
    assert all(isinstance(n, int) for n in options["integers"])
    assert isinstance(options["float"], float)
    original = {
        "token": token_hex(),
        "settings": {"cluster_name": None},
        "shards": {"Surface": {"settings": {}, "world": None}},
    }
    frozen = frozendict({
        "configuration": frozendict(original),
        "replace_permissions": True,
    })
    assert await observed_arguments(client, "configure", frozen, configured) == {
        "configuration": {**original, "token": "*" * 10},
        "replace_permissions": True,
    }
    assert (await client.get_config()).token == original["token"]
    assert (await client.call("read_configuration"))["cluster"]["token"] == "*" * 10
    model = {"configuration": ClusterConfig.from_dict(original)}
    received = await observed_arguments(client, "configure", model, configured)
    assert received["configuration"] == model["configuration"].to_dict()
    async with client.subscribe("events") as stream:
        assert (
            await client.replace_config(model["configuration"])
        ).to_dict() == configured
        assert (await stream.next()).records == [
            {"method": "configure", "arguments": received}
        ]
    saved = ClusterConfig(token=token_hex(), max_players=13)
    await client.replace_config(Save.from_files(saved.to_files()))
    assert (await client.get_config()).token == saved.token

    room = RoomId("local", 1)
    async with (
        Manager([host]) as manager,
        client.subscribe("events") as stream,
    ):
        async with asyncio.TaskGroup() as group:
            group.create_task(manager.get_status(room, game=False), eager_start=True)
            call = group.create_task(
                manager.call(room, "configure", model), eager_start=True
            )
            batch = group.create_task(
                manager.batch([room], Call("edit_configuration", arguments)),
                eager_start=True,
            )
            model.clear()
            payload.clear()
        assert call.result() == configured
        assert batch.result()[0].value == configured
        assert (await stream.next(1)).records == [
            {"method": "configure", "arguments": received}
        ]
        assert (await stream.next(1)).records == [
            {"method": "edit_configuration", "arguments": edits}
        ]

    with assert_raises(DstError) as invalid:
        await client.call("configure", {"configuration": [original["shards"]]})
    assert invalid.value.code == "invalid"
    with assert_raises(DstError, match="ClusterConfig"):
        await client.call("configure", {"configuration": Policy()})
    with assert_raises(DstError, match="Policy"):
        await client.call("set_policy", {"policy": ClusterSettings()})
    with assert_raises(DstError, match="Policy"):
        await client.call(
            "edit_configuration", {"changes": [("/policy", ClusterSettings())]}
        )


async def check_regeneration(client: AgentClient) -> None:
    for require_empty in (None, False, True):
        received = await observed_arguments(
            client, "regenerate", {"require_empty": require_empty}, None
        )
        assert received["require_empty"] is require_empty
    async with client.subscribe("events") as stream:
        seeds = {"Surface": 0, "Caves": 2**32 - 1}
        assert await client.regenerate(seeds=seeds, require_empty=True)
        assert (await stream.next()).records[0]["arguments"]["seeds"] == seeds
        await client.regenerate_shard(shard="Caves", seed=0)
        assert (await stream.next()).records[0]["arguments"]["seed"] == 0
    for invalid in (-1, 2**32, True):
        with assert_raises(DstError):
            await client.regenerate(seeds={"Surface": invalid})


async def check(socket: str, host: LocalHost) -> None:
    async with asyncio.timeout(5):
        client = await host.connect(1)
        assert client.command_timeout is None
        runtime = await client.get_runtime(shard="Surface")
        assert runtime.session_id == "SESSION"
        assert runtime.snapshot == 12
        assert runtime.seed == 12346
        assert runtime.seeded_regeneration
        assert (runtime.save_version, runtime.generated_on_save_version) == (5.27, 5.26)
        value = await fixture_state(client)
        assert value["exact"] == 9_007_199_254_740_993
        assert value["unsigned"] == 2**64 - 1
        assert isinstance(value["huge"], int)
        assert value["huge"] == 2**100
        assert value["nested"] == [None, False, 0, "", {"float": 0.25}]
        await check_configuration(client, host)
        await check_rpc(client)
        await check_regeneration(client)
        operation = asyncio.create_task(client.save())
        while (state := await fixture_state(client))["accepted"] == value["accepted"]:
            await asyncio.sleep(0.01)
        assert state["accepted"] == value["accepted"] + 1
        assert state["completed"] == value["completed"]
        assert not operation.done()
        operation.cancel()
        result = await asyncio.gather(operation, return_exceptions=True)
        assert isinstance(result[0], asyncio.CancelledError)
        await client.close()
        client = await AgentClient.connect(socket, announcement_interval=15)
        assert (await fixture_state(client))["completed"] == value["completed"]
        async with client.subscribe("events") as stream:
            assert await client.announce("release save")
            announcement = await anext(
                event
                async for batch in stream
                for event in batch.records
                if event["method"] == "announce"
            )
            assert announcement["arguments"]["interval"] == 15
        while (state := await fixture_state(client))["completed"] == value["completed"]:
            await asyncio.sleep(0.01)
        assert state["completed"] == value["completed"] + 1
        assert state["accepted"] == value["accepted"] + 1
        with assert_raises(
            DstError, message="invalid request reached transport"
        ) as raised:
            await client.give("KU_test", "goldnugget", count=65)
        assert raised.value.code == "invalid"
        await check_subscription(client, socket)
        await check_scopes(client)


def check_socket_paths(directory: str, program: list[str]) -> None:
    path = str(Path(directory) / "valid.sock")
    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind(path)
        listener.listen(1)
        alias = Path(directory) / "alias.sock"
        alias.symlink_to(path)
        for other, message in (
            (os.fsdecode(b"invalid-\xff"), "valid UTF-8"),
            (path, "duplicate target socket"),
            (str(alias), "duplicate target socket"),
        ):
            result = run_cli([
                *program,
                "--json",
                "call",
                "start",
                "--timeout",
                "0.2",
                "--socket",
                path,
                "--socket",
                other,
            ])
            assert result.returncode == 1, result.stderr
            assert message in json.loads(result.stderr)["error"]["message"]
        listener.setblocking(False)
        with assert_raises(BlockingIOError):
            listener.accept()


def check_interrupted_registration(directory: str, program: list[str]) -> None:
    path = str(Path(directory) / "starting.sock")
    arguments = [*program, "subscribe", "events", "--socket", path]
    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind(path)
        listener.listen(1)
        listener.settimeout(5)
        with subprocess.Popen(arguments) as child, listener.accept()[0] as peer:
            peer.settimeout(5)
            assert peer.recv(1)
            child.send_signal(signal.SIGINT)
            assert child.wait(timeout=2) == 0


def _pipe_bytes(fd: int) -> int:
    return int.from_bytes(fcntl.ioctl(fd, termios.FIONREAD, b"\0" * 4), sys.byteorder)


def check_interrupted_input(program: list[str]) -> None:
    commands = (
        ["host", "create", "-"],
        ["host", "run", "-", "--room", "0"],
        ["logs", "journal", "--query", "-"],
        ["logs", "telemetry", "-"],
        [
            "archive",
            "upload",
            "0",
            "--configuration",
            "-",
            "--bucket",
            "fixture",
            "--region",
            "us-east-1",
            "--endpoint",
            "http://127.0.0.1:9",
            "--access-key-id",
            "fixture",
            "--secret-access-key",
            "fixture",
        ],
    )
    for arguments, stop in product(commands, (signal.SIGINT, signal.SIGTERM)):
        child = subprocess.Popen([*program, *arguments], stdin=subprocess.PIPE)
        try:
            assert child.stdin is not None
            child.stdin.write(b"{")
            child.stdin.flush()
            wait_until(
                lambda stream=child.stdin: not _pipe_bytes(stream.fileno()),
                on_tick=lambda proc=child: _require_running(proc),
            )
            child.send_signal(stop)
            assert child.wait(timeout=5) == -stop
        finally:
            if child.poll() is None:
                child.kill()
            child.wait()
            if child.stdin is not None:
                child.stdin.close()


def check_blocked_output(command: list[str], stop: signal.Signals, status: int) -> None:
    read, write = os.pipe()
    with os.fdopen(read, "rb"), os.fdopen(write, "wb"):
        capacity = fcntl.fcntl(write, fcntl.F_SETPIPE_SZ, 4096)
        flags = fcntl.fcntl(write, fcntl.F_GETFL)
        # The cancellation report itself can stall when the caller uses 2>&1.
        errors_fd = write if stop == signal.SIGTERM else subprocess.PIPE
        child = subprocess.Popen(command, stdout=write, stderr=errors_fd)
        try:
            wait_until(
                lambda: _pipe_bytes(read) == capacity,
                on_tick=lambda: _require_running(child),
            )
            assert fcntl.fcntl(write, fcntl.F_GETFL) == flags
            child.send_signal(stop)
            _, errors = child.communicate(timeout=5)
            assert child.returncode == status, errors
            assert fcntl.fcntl(write, fcntl.F_GETFL) == flags
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()


def check_interrupted_output(root: Path, programs: list[list[str]]) -> None:
    reader = log_executable(root, "journal", JOURNAL)
    journal = ["logs", "journal", "--follow", "--executable", str(reader)]
    source, seeds = root / "source", root / "seeds.jsonl"
    write_room(source)
    seeds.write_text('{"Island":12346}\n')
    batch = ["map", "generate-many", "--source", str(source), str(seeds), "--full"]
    for program, stop in product(programs, (signal.SIGINT, signal.SIGTERM)):
        check_blocked_output([*program, *journal, '--query={"grep":"large"}'], stop, 0)
        reaped(reader)
        check_blocked_output([*program, *batch], stop, 1)


def _require_running(process: subprocess.Popen) -> None:
    assert process.poll() is None


def main() -> None:
    console_script = Path(sys.executable).with_name("dst-server")
    methods = json.loads(
        subprocess.check_output([console_script, "--json", "describe"], timeout=5)
    )
    assert methods == describe()
    assert any(method["name"] == "save" for method in methods)
    with tempfile.TemporaryDirectory(prefix="dst-python-") as directory:
        root = Path(directory)
        host = LocalHost(
            root / "rooms",
            root / "units",
            systemctl=write_executable(root, "systemctl", SYSTEMCTL),
            command_timeout=5,
        )
        asyncio.run(host.create(1, spec(1)))
        socket = str(root / "rooms/001/.dst-agent.sock")
        process = subprocess.Popen([sys.argv[1], socket], start_new_session=True)
        try:
            wait_until(
                lambda: Path(socket).exists(),
                on_tick=lambda: _require_running(process),
            )
            asyncio.run(check_consumer(socket, host))
            asyncio.run(check_live_socket(socket))
            asyncio.run(check(socket, host))
            descriptors = Path(f"/proc/{process.pid}/fd")
            baseline = len(list(descriptors.iterdir()))
            code = (
                "import asyncio; from dst_server import AgentClient; "
                "asyncio.run(AgentClient.connect(" + repr(socket) + "))"
            )
            subprocess.run([sys.executable, "-c", code], check=True, timeout=5)
            wait_until(lambda: len(list(descriptors.iterdir())) == baseline)
            programs = [[sys.executable, "-I", "-m", "dst_server"]]
            if len(sys.argv) > 2:
                programs.append(sys.argv[2:])
            check_socket_paths(directory, programs[-1])
            check_interrupted_registration(directory, programs[-1])
            for program in programs:
                check_interrupted_input(program)
            check_interrupted_output(Path(directory), programs)
            for program, shutdown_signal in product(
                programs, (signal.SIGINT, signal.SIGTERM)
            ):
                with subprocess.Popen(
                    [
                        *program,
                        "subscribe",
                        "events",
                        "--socket",
                        socket,
                    ],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.PIPE,
                ) as subscriber:
                    wait_until(
                        lambda: len(list(descriptors.iterdir())) > baseline,
                        on_tick=lambda proc=subscriber: _require_running(proc),
                    )
                    subscriber.send_signal(shutdown_signal)
                    _, diagnostics = subscriber.communicate(timeout=5)
                    assert subscriber.returncode == 0, diagnostics
                wait_until(lambda: len(list(descriptors.iterdir())) == baseline)
        finally:
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGINT)
            process.wait(timeout=5)
            assert process.returncode == 0
    print(
        "Python native transport, cancellation, loop replacement and exit checks passed"
    )


if __name__ == "__main__":
    main()

"""Export an owned room without service control or temporary disk artifacts."""

# Child programs, paths and credentials are local disposable fixtures.
# ruff: file-ignore[suspicious-subprocess-import, subprocess-without-shell-equals-true, hardcoded-password-argument]

import fcntl
import json
import os
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import (
    SAVED_WORLD,
    add_saved_world,
    fake_s3_server,
    run_cli,
)
from dst_server.rooms import Catalog, Room, RoomStore


def arguments(directory: Path) -> list[str]:
    program = sys.argv[1:] or [sys.executable, "-I", "-m", "dst_server"]
    return [*program, "--json", "archive", "--root", str(directory / "rooms")]


def command(
    directory: Path, output: Path, *options: str
) -> subprocess.CompletedProcess[str]:
    return run_cli([
        *arguments(directory),
        "export",
        "7",
        "--output",
        str(output),
        *options,
    ])


def check(directory: Path) -> None:
    store = RoomStore(directory / "rooms")
    store.save(
        Room(
            number=7,
            cluster=Catalog.lst().build_template(
                "pure_survival", number=7, token="archive-cli-fixture-token"
            ),
        )
    )
    output = directory / "room.7z"
    result = command(directory, output, "--archive-root", "shared-room")
    assert result.returncode == 0, result.stderr
    receipt = json.loads(result.stdout)
    assert receipt["filename"].startswith("DST-shared-room-")
    assert receipt["path"] == str(output)
    contents = output.read_bytes()
    assert contents.startswith(b"7z\xbc\xaf\x27\x1c")
    assert stat.S_IMODE(output.stat().st_mode) == 0o600

    existing = command(directory, output)
    assert existing.returncode == 1
    assert output.read_bytes() == contents

    invalid = directory / os.fsdecode(b"room-\xff.7z")
    rejected = command(directory, invalid)
    assert rejected.returncode == 1, rejected.stderr
    assert "valid UTF-8" in json.loads(rejected.stderr)["error"]["message"]
    assert not invalid.exists()

    locked = directory / "locked.7z"
    with (directory / "rooms/007/.dst-room.lock").open("r+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        exported = command(directory, locked)
        assert exported.returncode == 0, exported.stderr
        assert locked.read_bytes().startswith(b"7z\xbc\xaf\x27\x1c")
    assert not (directory / "rooms/007/.dst-archives").exists()

    room = directory / "rooms/007"
    add_saved_world(room)
    add_saved_world(room, "cave", "FEDCBA9876543210")
    client = directory / "client.7z"
    exported = command(directory, client, "--client-compatible")
    assert exported.returncode == 0, exported.stderr
    assert json.loads(exported.stdout)["filename"].startswith("DST-Cluster_7-")
    check_import(directory, client)
    invalid_level = command(
        directory, directory / "invalid-level.7z", "--compression-level", "10"
    )
    assert invalid_level.returncode == 2, invalid_level.stderr
    assert not (directory / "invalid-level.7z").exists()

    check_upload_termination(directory, stage="part")
    check_upload_termination(directory, stage="complete")
    check_upload_termination(directory, stage="complete", blocked=True)


def check_import(directory: Path, source: Path) -> None:
    before = sorted(directory.iterdir())
    inspect = [*arguments(directory), "import", str(source)]
    parsed = run_cli(inspect)
    assert parsed.returncode == 0, parsed.stderr
    result = json.loads(parsed.stdout)
    assert result["path"] is None
    assert "cluster.ini" in result["files"]
    assert sorted(directory.iterdir()) == before
    restored = directory / "restored"
    restore = [*inspect, "--output", str(restored)]
    imported = run_cli(restore)
    assert imported.returncode == 0, imported.stderr
    result_config = json.loads(imported.stdout)
    assert result_config["path"] == str(restored)
    assert result_config["configuration"]["settings"]["cluster_name"]
    assert (restored / "cluster_token.txt").read_bytes() == b""
    assert (restored / "cluster.ini").is_file()
    assert not (restored / ".dst-server.json").exists()
    existing_import = run_cli(restore)
    assert existing_import.returncode == 1
    assert "already exists" in existing_import.stderr

    world = restored / "Master/save/session/0123456789ABCDEF/0000000001"
    assert world.read_bytes() == SAVED_WORLD
    check_apply(directory, source, restored)


def check_runtime_apply(apply: list[str], client_output: Path) -> None:
    cluster_ini = client_output / "cluster.ini"
    cluster_ini.write_text(
        "[NETWORK]\ncluster_name = Existing\ncluster_password = private-password\n"
        "[SHARD]\nshard_enabled = true\nmaster_ip = localhost\n"
        "cluster_key = private-key\n"
        "[STEAM]\nsteam_group_id = 456\nsteam_group_only = true\n"
        "steam_group_admins = true\n"
    )
    retained = {
        "cluster_token.txt": b"private-token\n",
        "adminlist.txt": b"KU_local001\n",
        "whitelist.txt": b"KU_local002\r\n",
        "blocklist.txt": b"KU_local003\xba\xff\n",
    }
    for name, contents in retained.items():
        (client_output / name).write_bytes(contents)
    masked = "**********"
    overrides = client_output / "Master/modoverrides.lua"
    overrides.write_text("return {local_mod={enabled=true}}\n")
    result = run_cli(apply)
    assert result.returncode == 0, result.stderr
    receipt = json.loads(result.stdout)
    assert receipt["level"] == "runtime"
    assert receipt["path"] == str(client_output)
    config = receipt["configuration"]
    assert config["settings"]["cluster_name"] == "Existing"
    assert "local_mod" not in overrides.read_text()
    assert not {"adminlist", "whitelist", "blocklist"} & config.keys()
    assert config["token"] == config["settings"]["cluster_key"] == masked
    assert config["settings"]["cluster_password"] == masked
    for secret in ("KU_local", "private-token", "private-password", "private-key"):
        assert secret not in result.stdout + result.stderr
    for name, contents in retained.items():
        assert (client_output / name).read_bytes() == contents
    result = run_cli([*apply, "--level", "all"])
    assert result.returncode == 0, result.stderr
    settings = json.loads(result.stdout)["configuration"]["settings"]
    assert settings["cluster_name"] != "Existing"
    assert settings["cluster_password"] == masked
    assert settings["steam_group_id"] == 456
    assert settings["steam_group_only"] is True
    assert settings["steam_group_admins"] is True
    assert "private-password" not in result.stdout + result.stderr
    assert "cluster_password = private-password" in cluster_ini.read_text()
    for name, contents in retained.items():
        assert (client_output / name).read_bytes() == contents


def check_apply(directory: Path, client_input: Path, client_output: Path) -> None:
    apply = [
        *arguments(directory),
        "restore",
        str(client_input),
        str(client_output),
    ]
    check_runtime_apply(apply, client_output)
    for options in [["--output", str(directory / "conflict")], ["--level", "invalid"]]:
        result = run_cli([*apply, *options])
        assert result.returncode == 2, result.stderr
    with (client_output / ".dst-room.lock").open("r+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        result = run_cli(apply)
        assert result.returncode == 1
        assert "busy" in result.stderr

    world = client_output / "Master/save/session/0123456789ABCDEF/0000000001"
    before = world.read_bytes()
    for cwd in [client_output, client_output / "Master"]:
        current = apply.copy()
        current[0] = str(Path(current[0]).absolute())
        if cwd == client_output:
            current[-1] = "."
        inode = cwd.stat().st_ino
        result = run_cli(current, cwd=cwd)
        assert result.returncode == 1, result.stderr
        assert "current working directory" in result.stderr
        assert cwd.stat().st_ino == inode
        assert world.read_bytes() == before

    invalid = directory / os.fsdecode(b"destination-\xff")
    for operation in ["import", "restore"]:
        if operation == "restore":
            shutil.copytree(client_output, invalid)
            (invalid / world.relative_to(client_output)).write_bytes(
                b"keep previous world"
            )
        result = run_cli([
            *arguments(directory),
            operation,
            str(client_input),
            *(["--output"] if operation == "import" else []),
            str(invalid),
        ])
        assert result.returncode == 1, result.stderr
        assert "valid UTF-8" in result.stderr
        if operation == "import":
            assert not invalid.exists()
        else:
            assert (
                invalid / world.relative_to(client_output)
            ).read_bytes() == b"keep previous world"


def check_upload_termination(
    directory: Path, *, stage: str, blocked: bool = False
) -> None:
    read, write = os.pipe()
    with (
        os.fdopen(read, "rb"),
        os.fdopen(write, "wb"),
        fake_s3_server(pause_at=stage) as s3,
        subprocess.Popen(
            [
                *arguments(directory),
                "upload",
                "7",
                "--client-compatible",
                "--bucket",
                "fixture",
                "--endpoint",
                s3.endpoint,
                "--access-key-id",
                "fixture-key",
                "--secret-access-key",
                "fixture-secret",
                "--object-prefix",
                "shared/",
                "--url-prefix",
                "https://assets.invalid/",
            ],
            env={
                **os.environ,
                "AWS_ALLOW_HTTP": "true",
                "NO_PROXY": "127.0.0.1",
                "no_proxy": "127.0.0.1",
            },
            stdout=write if blocked else subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        ) as process,
    ):
        try:
            assert s3.receiving.wait(15), "upload did not reach the local fixture"
            if blocked:
                capacity = fcntl.fcntl(write, fcntl.F_GETPIPE_SZ)
                assert os.write(write, b"x" * capacity) == capacity
            process.send_signal(signal.SIGTERM)
            # Allow the CLI to handle SIGTERM while the request is still in flight.
            time.sleep(0.1)
            assert process.poll() is None
            s3.release.set()
            stdout, stderr = process.communicate(timeout=5)
            if stage == "part":
                assert process.returncode == 1, stderr
                assert s3.aborted.is_set(), "CLI exited before multipart abort"
                assert "archive upload cancelled" in stderr
                return

            assert not s3.aborted.is_set()
            key = s3.requests[-1][0].removeprefix("/fixture/").partition("?")[0]
            assert key.startswith("shared/DST-Cluster_7-")
            if blocked:
                assert process.returncode == 1, stderr
                message = json.loads(stderr)["error"]["message"]
                assert "committed" in message
                assert key in message
                assert "timed out" in message
                assert "assets.invalid" not in stderr
                assert "fixture-key" not in stderr
                assert "fixture-secret" not in stderr
            else:
                assert process.returncode == 0, stderr
                assert json.loads(stdout)["key"] == key
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temporary:
        check(Path(temporary))

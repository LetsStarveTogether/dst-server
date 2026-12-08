"""Shared Podman, hashing, and status helpers for native container test harnesses."""

import hashlib
import json
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any

IDMAP = "idmap=uids=0-1000-1;gids=0-1000-1"


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_report(root: Path, report: Any, *, atomic: bool = False) -> None:
    payload = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    target = root / "report.json"
    if atomic:
        temporary = root / "report.tmp"
        temporary.write_text(payload, encoding="utf-8")
        temporary.replace(target)
    else:
        target.write_text(payload, encoding="utf-8")


def podman_run_command(
    *,
    name: str,
    cluster: Path,
    cluster_target: str,
    scripts: Path,
    binary: Path,
    binary_target: str,
    env: Mapping[str, str] | None = None,
    extra_flags: Sequence[str] = (),
    extra_volumes: Sequence[str] = (),
    entrypoint: str | None = None,
    image: str | None = None,
) -> list[str]:
    command = [
        "podman",
        "run",
        *extra_flags,
        "--rm",
        "--init",
        "--pull=never",
        "--name",
        name,
    ]
    for key, value in (env or {}).items():
        command.extend(["-e", f"{key}={value}"])
    command.extend([
        "-v",
        f"{cluster}:{cluster_target}:{IDMAP}",
        "-v",
        f"{cluster}/mods:/install/mods:{IDMAP}",
        *(arg for volume in extra_volumes for arg in ("-v", volume)),
        "-v",
        f"{scripts}:/install/data/databundles/scripts.zip:ro",
        "-v",
        f"{binary}:{binary_target}:ro",
    ])
    if entrypoint is not None:
        command.extend(["--entrypoint", entrypoint])
    if image is not None:
        command.append(image)
    return command


def shards_ready(state: Mapping[str, Any]) -> bool:
    return all(
        shard["readiness"]["world_loaded"]
        and shard["readiness"]["control_ready"]
        and not shard["readiness"]["missing_shards"]
        for shard in state["shards"]
    )


def assert_clean_stop(
    value: Mapping[str, Any], expected: set[str] | None = None
) -> None:
    if expected is not None:
        assert {shard["shard"] for shard in value["shards"]} == expected, value
    for shard in value["shards"]:
        result = shard["result"]
        assert result["status"] == "success", shard
        assert result["value"]["forced"] is False, shard
        assert result["value"]["output_drained"] is True, shard
        assert result["value"]["returncode"] == 0, shard

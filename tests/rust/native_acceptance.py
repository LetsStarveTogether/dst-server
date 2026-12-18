"""Run the opt-in native engine acceptance matrix in isolated Podman containers.

The supplied image must contain the game under /install and run as UID 1000.
The binary must be compatible with the supplied image.
"""

# Standalone native harnesses invoke explicit trusted executables and print reports.
# ruff: file-ignore[suspicious-subprocess-import, subprocess-without-shell-equals-true, start-process-with-partial-path, print]

import argparse
import hashlib
import json
import os
import subprocess
import time
from pathlib import Path
from typing import Any

from native_agent import call, check_mode_log, exercise_mode, ready, recording_env, stop
from native_common import digest, podman_run_command
from native_parity import BUILD, compare_generated, execute, run_matrix, unverified
from native_portals import check_portals
from prepare_probe import prepare


def save_hashes(cluster: Path) -> dict[str, str]:
    return {
        str(path.relative_to(cluster)): digest(path)
        for path in cluster.rglob("*")
        if path.is_file() and "save" in path.relative_to(cluster).parts
    }


def check_save(binary: Path, fixture: Path, state: dict, report: dict) -> None:
    names = {shard["name"] for shard in state["shards"]}
    assert names == {"surface", "world-2"}, state
    before = {
        name: call(binary, fixture, report, "runtime", shard=name) for name in names
    }
    existing = {
        file
        for name in names
        for file in (fixture / "cluster" / name / "save" / "session").glob("*/*")
    }
    assert call(binary, fixture, report, "save") is True
    deadline = time.monotonic() + 120
    saved = {}
    while names - saved.keys():
        for name in names - saved.keys():
            runtime = call(binary, fixture, report, "runtime", shard=name)
            assert runtime["session_id"] == before[name]["session_id"], runtime
            if runtime["snapshot"] > before[name]["snapshot"]:
                catalog = call(binary, fixture, report, "list_snapshots", shard=name)
                assert catalog["session_id"] == runtime["session_id"], catalog
                worlds = (
                    fixture
                    / "cluster"
                    / name
                    / "save"
                    / entry["world_file"].removeprefix("save/")
                    for entry in catalog["snapshots"]
                    if entry["world_file"]
                    and entry["snapshot_id"] >= before[name]["snapshot"]
                )
                if any(
                    world not in existing and world.is_file() and world.stat().st_size
                    for world in worlds
                ):
                    saved[name] = runtime
        if names - saved.keys():
            assert time.monotonic() < deadline, ("native save did not finish", saved)
            time.sleep(0.2)
    report["saved"] = saved


def run_map(binary: Path, *arguments: str | Path) -> dict:
    result = subprocess.run(
        [binary, "--json", "map", *arguments],
        capture_output=True,
        check=True,
        timeout=150,
    )
    return json.loads(result.stdout)


def check_regeneration(binary: Path, fixture: Path, report: dict) -> None:
    cluster = fixture / "cluster"
    reference = fixture / "regeneration"
    seeds = {name: runtime["seed"] for name, runtime in report["saved"].items()}
    # Klei drops preset defaults from worldgenoverride.lua when saving.
    # Reproduce the settings the running room will actually load.
    run_map(
        binary,
        "generate",
        "--engine",
        "rust",
        "--source",
        cluster,
        "--seeds",
        json.dumps(seeds),
        "--snapshots",
        reference,
    )
    call(
        binary,
        fixture,
        report,
        "regenerate",
        {"require_empty": True, "seeds": seeds},
        timeout=180,
    )
    for name, runtime in report["saved"].items():
        old_session = runtime["session_id"]
        assert not (cluster / name / "save/session" / old_session).exists()
        (retired,) = (cluster / "trash").glob(f"*_{old_session}")
        assert any(file.name.isdigit() for file in retired.iterdir())
        current = call(binary, fixture, report, "runtime", shard=name)
        assert current["seed"] == seeds[name]
        (original,) = (reference / name / "save/session").glob("*/0000000002")
        generated = (
            cluster / name / "save/session" / current["session_id"] / original.name
        )
        diff = compare_generated(binary, original, generated)
        assert not diff["sections"], diff
        assert not diff["prefabs"], diff
        assert diff["left"]["companion"] == diff["right"]["companion"]


def check_map_refresh(binary: Path, fixture: Path, report: dict) -> None:
    cluster = fixture / "cluster"
    exported = fixture / "map-refresh"
    views = run_map(binary, "refresh", cluster, "--snapshots", exported)
    assert set(views) == set(report["saved"])
    assert len({view["origin"]["snapshot_id"] for view in views.values()}) == 1
    for name, view in views.items():
        origin = view["origin"]
        previous = report["saved"][name]
        assert origin["stage"] == "saved"
        assert origin["shard"] == name
        assert origin["session"] == previous["session_id"]
        snapshot = origin["snapshot_id"]
        assert snapshot >= previous["snapshot"]
        world = Path(name, "save", "session", origin["session"], f"{snapshot:010}")
        assert digest(exported / world) == digest(cluster / world)
        metadata = world.with_suffix(".meta")
        assert (exported / metadata).exists() == (cluster / metadata).exists()
        if (exported / metadata).exists():
            assert digest(exported / metadata) == digest(cluster / metadata)
        reread = run_map(binary, "read", exported / world)
        reread["origin"].update(shard=name, snapshot_id=snapshot)
        assert reread == view
    report["map_refresh"] = {name: view["origin"] for name, view in views.items()}


def check_world_lifecycle(
    binary: Path, fixture: Path, state: dict, report: dict, previous: dict | None
) -> dict:
    if previous is None:
        outbound = check_portals(binary, fixture, report, None)
        assert outbound["shards"] == {"surface": "1", "world-2": "7"}, outbound
        report["portals"] = [outbound]
        check_save(binary, fixture, state, report)
        check_map_refresh(binary, fixture, report)
        return report
    previous["portals"].append(
        check_portals(binary, fixture, report, previous["portals"][0])
    )
    check_regeneration(binary, fixture, previous)
    return previous


def check_playable(cluster: Path) -> None:
    playable = cluster / "playable"
    assert (playable / "mods").is_dir()
    missing = save_hashes(cluster / "rust").items() - save_hashes(playable).items()
    assert not missing, missing


def container_name(room: str) -> str:
    return f"dst-native-{os.getpid()}-{room}"


def check_image(root: Path, image: str) -> None:
    if os.getuid() != 0:
        unverified(root, "run as root with rootful Podman")
    try:
        version = subprocess.run(
            [
                "podman",
                "run",
                "--rm",
                "--pull=never",
                "--network",
                "none",
                "--entrypoint",
                "/bin/cat",
                image,
                "/install/version.txt",
            ],
            check=True,
            capture_output=True,
            timeout=45,
            text=True,
        ).stdout.strip()
    except (OSError, subprocess.SubprocessError) as error:
        unverified(root, f"Cannot read the dedicated server build. {error}")
    if version != BUILD:
        unverified(root, f"Game build {version!r} differs from {BUILD}")


def main() -> None:  # ruff: ignore[too-many-locals, too-many-statements]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument(
        "--scripts",
        type=Path,
        required=True,
        help="Packaged scripts.zip from the image",
    )
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    binary = args.binary.resolve()
    check_image(root, args.image)
    bundle = args.scripts.resolve()

    def container(room: str, mode: str = "both") -> list[str]:
        return podman_run_command(
            name=container_name(room),
            cluster=root / room / "cluster",
            cluster_target="/p0/cluster",
            scripts=bundle,
            binary=binary,
            binary_target="/p0/dst-server",
            env={
                "OTEL_SDK_DISABLED": "true",
                **recording_env(mode),
            },
            extra_flags=("--network", "none"),
            entrypoint="/p0/dst-server",
            image=args.image,
        )

    def remove(room: str) -> None:
        subprocess.run(
            ["podman", "rm", "--force", "--ignore", container_name(room)],
            capture_output=True,
            check=True,
            timeout=45,
        )

    def launch(room: str, label: str, arguments: list[str]) -> int:
        try:
            return execute(root / room, label, [*container(room), *arguments])
        finally:
            remove(room)

    def run(
        room: str, label: str, command: str, *arguments: str, success: bool = True
    ) -> dict[str, Any] | None:
        code = launch(
            room,
            label,
            [command, "--cluster", "/p0/cluster", "--timeout", "180", *arguments],
        )
        assert (code == 0) == success, (room, label, code)
        print(room, label, "passed", flush=True)
        return (
            json.loads((root / room / f"{label}.json").read_text()) if success else None
        )

    generation = run_matrix(
        binary, root, launch, Path("/install"), mount=Path("/p0/cluster")
    )
    rust = json.loads((root / "two/map-rust.json").read_text())
    check_playable(root / "two/cluster")
    for room, count in (("one", 1), ("two", 2), ("five", 5)):
        if room != "two":
            prepare(root / room, count)
        report = run(room, "normal", "probe", "--rounds", "2")
        assert report["passed"]
    # Use known portal pairs here. Random forests can omit an entrance.
    fixture = root / "agent"
    fixture.mkdir()
    cluster = (root / "two/cluster/playable").rename(fixture / "cluster")
    (cluster / ".dst-server.json").write_text(
        json.dumps({"policy": {"mod_auto_update": False}})
    )
    lifecycle = None
    for mode in ("both", "off", "statistics", "logs"):
        agent_log = fixture / f"{mode}.log"
        with (
            agent_log.open("wb") as log,
            subprocess.Popen(
                [
                    *container("agent", mode),
                    "agent",
                    "--cluster",
                    "/p0/cluster",
                    "--offline",
                ],
                stdout=log,
                stderr=log,
            ) as process,
        ):
            try:
                report = {"calls": [], "exits": []}
                state = ready(binary, fixture, report, process)
                exercise_mode(binary, fixture, report, mode)
                if mode in {"both", "off"}:
                    lifecycle = check_world_lifecycle(
                        binary, fixture, state, report, lifecycle
                    )
                stop(binary, fixture, report, process)
            finally:
                remove("agent")
        check_mode_log(agent_log, mode)
    assert lifecycle is not None
    assert lifecycle["portals"][0]["sessions"] == {
        name: shard["map"]["origin"]["session"]
        for name, shard in rust["shards"].items()
    }
    assert {entry["shard"] for entry in lifecycle["exits"][0]["shards"]} == set(
        lifecycle["saved"]
    )
    (fixture / "lifecycle.json").write_text(json.dumps(lifecycle, indent=2) + "\n")
    catalog = run("five", "recovery-catalog", "probe-recovery")
    assert catalog["passed"]
    assert not catalog["worlds_loaded"]
    targets = {
        name: dict(session_id=record["session_id"], **record["snapshots"][1])
        for name, record in catalog["shards"].items()
    }
    (root / "five/cluster/targets.json").write_text(json.dumps(targets))
    applied = run(
        "five",
        "recovery-apply",
        "probe-recovery",
        "--targets",
        "/p0/cluster/targets.json",
    )
    assert all(
        record["changed"] and record["generation"] == 1
        for record in applied["shards"].values()
    )
    repeated = run(
        "five",
        "recovery-repeat",
        "probe-recovery",
        "--targets",
        "/p0/cluster/targets.json",
    )
    assert all(
        not record["changed"] and record["generation"] == 1
        for record in repeated["shards"].values()
    )
    invalid = {
        name: {
            **record,
            "session_id": "0000000000000000",
            "world_file": f"session/0000000000000000/{record['snapshot_id']:010}",
        }
        for name, record in targets.items()
    }
    (root / "five/cluster/invalid-targets.json").write_text(json.dumps(invalid))
    before = save_hashes(root / "five/cluster")
    run(
        "five",
        "recovery-invalid",
        "probe-recovery",
        "--targets",
        "/p0/cluster/invalid-targets.json",
        success=False,
    )
    failure = (root / "five/recovery-invalid.log").read_text()
    assert "world file is missing" in failure
    assert "0000000000000000/" in failure
    assert "probe: spawned" not in failure
    assert save_hashes(root / "five/cluster") == before
    run("five", "post-recovery", "probe", "--rounds", "2")
    # Start without a shard index so no earlier explicit account setting can leak in.
    default = prepare(root / "default-player", 1)
    server = default / "surface/server.ini"
    server.write_text(server.read_text().replace("encode_user_path = true\n", ""))
    assert "encode_user_path" not in server.read_text()
    player = run("default-player", "player", "probe-player", "--health", "63")
    observed = player["synthetic_player"]
    assert observed["encoded"] is True, observed
    assert Path(observed["file"]).parent.name == "A7G443218OFV", observed
    assert (default / "surface/save" / observed["file"]).is_file(), observed

    players = []
    for encoded in (True, False):
        label = "player" if encoded else "raw-player"
        server = root / "one/cluster/surface/server.ini"
        server.write_text(
            server.read_text().replace(
                "encode_user_path = true", f"encode_user_path = {str(encoded).lower()}"
            )
        )
        initial = run("one", label + "-63", "probe-player", "--health", "63")
        player = initial["synthetic_player"]
        assert player["health"] == 63
        assert player["encoded"] == encoded
        original_file = root / "one/cluster/surface/save" / player["file"]
        original = original_file.read_bytes()
        changed = run("one", label + "-31", "probe-player", "--health", "31")
        assert changed["synthetic_player"]["health"] == 31
        shard = initial["shards"][0]
        snapshot = initial["saved_snapshot"]
        session = shard["runtime"]["session_id"]
        target = {
            "surface": {
                "session_id": session,
                "snapshot_id": snapshot,
                "world_file": f"session/{session}/{snapshot:010}",
            }
        }
        (root / "one/cluster/targets.json").write_text(json.dumps(target))
        recovered = run(
            "one",
            label + "-recovery",
            "probe-recovery",
            "--targets",
            "/p0/cluster/targets.json",
        )
        assert recovered["shards"]["surface"]["changed"]
        assert original_file.read_bytes() == original
        assert all(
            int(path.name) <= snapshot
            for path in original_file.parent.iterdir()
            if path.name.isdigit()
        )
        restored = run("one", label + "-restored", "probe-player")
        assert restored["synthetic_player"]["health"] == 63
        assert restored["synthetic_player"]["encoded"] == encoded
        players.append({
            "encoded": encoded,
            "target_snapshot": snapshot,
            "original_sha256": hashlib.sha256(original).hexdigest(),
            "restored_health": 63,
        })
    summary = {
        "passed": True,
        "image": args.image,
        "binary_sha256": digest(binary),
        "bundle_sha256": digest(bundle),
        "normal_world_counts": [1, 2, 5],
        "normal_rounds": 2,
        "map_generation": generation,
        "modes": ["off", "statistics", "logs", "both"],
        "agent_saved_shards": sorted(lifecycle["saved"]),
        "recovery_fixed_targets": targets,
        "recovery_repeat_changed": False,
        "invalid_session_unchanged_files": len(before),
        "default_encode_user_path": observed["encoded"],
        "players": players,
        "actual_connected_players": 0,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()

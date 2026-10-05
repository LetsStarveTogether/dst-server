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

from native_agent import call, check_profile_log, exercise_profile, ready, stop
from native_common import digest, podman_run_command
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


def check_regeneration(binary: Path, fixture: Path, report: dict) -> None:
    cluster = fixture / "cluster"
    call(binary, fixture, report, "regenerate", {"require_empty": True}, timeout=180)
    for name, runtime in report["saved"].items():
        old_session = runtime["session_id"]
        assert not (cluster / name / "save/session" / old_session).exists()
        (retired,) = (cluster / "trash").glob(f"*_{old_session}")
        assert any(file.name.isdigit() for file in retired.iterdir())


def check_map_refresh(binary: Path, fixture: Path, report: dict) -> None:
    def maps(*arguments: str | Path) -> dict:
        result = subprocess.run(
            [binary, "--json", "map", *arguments],
            capture_output=True,
            check=True,
            timeout=150,
        )
        return json.loads(result.stdout)

    cluster = fixture / "cluster"
    exported = fixture / "map-refresh"
    views = maps("refresh", cluster, "--snapshots", exported)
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
        reread = maps("read", exported / world)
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


def generated_files(
    root: Path, seeds: dict[str, int], report: dict
) -> tuple[str, dict[str, Path]]:
    assert report["shards"].keys() == seeds.keys()
    builds = set()
    files = {}
    for name, expected in seeds.items():
        origin = report["shards"][name]["map"]["origin"]
        assert origin["build_version"]
        builds.add(origin["build_version"])
        assert origin["stage"] == "at_generation"
        assert origin["seed"] in {expected, str(expected)}
        assert origin["shard"] == name
        assert origin["session"]
        assert origin["snapshot_id"] >= 1
        session = root / name / "save/session" / origin["session"]
        files[name] = session / f"{origin['snapshot_id']:010}"
        assert files[name].is_file(), files[name]
    assert len(builds) == 1, (root, builds)
    return builds.pop(), files


def check_generated(
    binary: Path, cluster: Path, seeds: dict[str, int], game: dict, rust: dict
) -> dict:
    game_build, native = generated_files(cluster / "game", seeds, game)
    rust_build, generated = generated_files(cluster / "rust", seeds, rust)
    status = "matched"
    shards = {}
    for name in seeds:
        assert generated[name].name == "0000000002", generated[name]
        result = subprocess.run(
            [binary, "map", "compare-generated", native[name], generated[name]],
            check=True,
            capture_output=True,
            timeout=30,
        )
        diff = json.loads(result.stdout)
        assert all(isinstance(diff[key], list) for key in ("sections", "prefabs")), diff
        attempts = game["shards"][name]["attempts"]
        attempt = rust["shards"][name]["attempt"]
        attempts_match = attempts == {
            "generate_new_calls": 1,
            "finished_attempts": attempt,
            "retries": attempt - 1,
            "exhausted_calls": 0,
            "outer_restarts": 0,
        }
        meta_matches = (
            native[name].with_suffix(".meta").read_bytes()
            == generated[name].with_suffix(".meta").read_bytes()
        )
        shards[name] = {
            "game_attempts": attempts,
            "rust_attempt": attempt,
            "attempts_match": attempts_match,
            "meta_matches": meta_matches,
            "differences": diff,
        }
        if (
            not attempts_match
            or not meta_matches
            or diff != {"sections": [], "prefabs": []}
        ):
            status = "mismatch"
    if game_build != rust_build:
        status = "cross_build"
        print(
            f"::warning::Game {game_build} differs from Rust target {rust_build}. "
            "Generation parity cannot be verified across builds.",
            flush=True,
        )
    report = {
        "status": status,
        "game_build": game_build,
        "rust_build": rust_build,
        "shards": shards,
    }
    (cluster.parent / "map-comparison.json").write_text(
        json.dumps(report, indent=2) + "\n"
    )
    assert status != "mismatch", report
    return report


def check_playable(cluster: Path) -> None:
    playable = cluster / "playable"
    assert (playable / "mods").is_dir()
    missing = save_hashes(cluster / "rust").items() - save_hashes(playable).items()
    assert not missing, missing


def container_name(room: str) -> str:
    return f"dst-native-{os.getpid()}-{room}"


def main() -> None:  # ruff: ignore[too-many-locals, too-many-statements]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--source-scripts", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    binary = args.binary.resolve()
    bundle = root / "scripts.zip"
    subprocess.run(
        [
            str(binary),
            "scripts",
            "build",
            str(args.source_scripts.resolve()),
            "--output",
            str(bundle),
        ],
        check=True,
    )
    # These native tests use rootful Podman with idmapped mounts for image UID 1000.
    if os.getuid() != 0:
        parser.error("run as root with rootful Podman (for example: sudo -E python3)")

    def container(room: str, profile: str = "play") -> list[str]:
        return podman_run_command(
            name=container_name(room),
            cluster=root / room / "cluster",
            cluster_target="/p0/cluster",
            scripts=bundle,
            binary=binary,
            binary_target="/p0/dst-server",
            env={
                "OTEL_SDK_DISABLED": "true",
                "DST_SERVER_TELEMETRY_PROFILE": profile,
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

    def invoke(
        room: str, label: str, arguments: list[str], *, success: bool = True
    ) -> dict[str, Any] | None:
        fixture = root / room
        try:
            with (
                (fixture / f"{label}.json").open("w") as report,
                (fixture / f"{label}.log").open("w") as log,
            ):
                result = subprocess.run(
                    [*container(room), *arguments],
                    stdout=report,
                    stderr=log,
                    timeout=240,
                    check=False,
                )
            assert (result.returncode == 0) == success, (room, label, result.returncode)
            print(room, label, "passed", flush=True)
            return (
                json.loads((fixture / f"{label}.json").read_text()) if success else None
            )
        finally:
            remove(room)

    def run(
        room: str, label: str, command: str, *arguments: str, success: bool = True
    ) -> dict[str, Any] | None:
        return invoke(
            room,
            label,
            [command, "--cluster", "/p0/cluster", "--timeout", "180", *arguments],
            success=success,
        )

    for room, count in (("one", 1), ("two", 2), ("five", 5)):
        prepare(root / room, count)
        report = run(room, "normal", "probe", "--rounds", "2")
        assert report["passed"]
    seeds = {"surface": 12346, "world-2": 12347}
    generate = [
        "map",
        "generate",
        "/p0/cluster",
        "--stage",
        "at-generation",
        "--seeds",
        json.dumps(seeds),
        "--snapshots",
    ]
    game = invoke(
        "two",
        "map-generate",
        [
            *generate,
            "/p0/cluster/game",
            "--install",
            "/install",
            "--timeout",
            "180",
        ],
    )
    rust = invoke(
        "two",
        "map-rust",
        [
            *generate,
            "/p0/cluster/rust",
            "--engine",
            "rust",
            "--playable",
            "/p0/cluster/playable",
        ],
    )
    generation = check_generated(binary, root / "two/cluster", seeds, game, rust)
    check_playable(root / "two/cluster")
    # Use known portal pairs here. Random forests can omit an entrance.
    fixture = root / "agent"
    fixture.mkdir()
    cluster = (root / "two/cluster/playable").rename(fixture / "cluster")
    (cluster / ".dst-server.json").write_text(
        json.dumps({"policy": {"mod_auto_update": False}})
    )
    lifecycle = None
    for profile in ("play", "off", "timeline"):
        agent_log = fixture / f"{profile}.log"
        with (
            agent_log.open("wb") as log,
            subprocess.Popen(
                [
                    *container("agent", profile),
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
                exercise_profile(binary, fixture, report, profile)
                if profile in {"play", "off"}:
                    lifecycle = check_world_lifecycle(
                        binary, fixture, state, report, lifecycle
                    )
                stop(binary, fixture, report, process)
            finally:
                remove("agent")
        check_profile_log(agent_log, profile)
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
        "profiles": ["off", "timeline", "play"],
        "agent_saved_shards": sorted(lifecycle["saved"]),
        "recovery_fixed_targets": targets,
        "recovery_repeat_changed": False,
        "invalid_session_unchanged_files": len(before),
        "players": players,
        "actual_connected_players": 0,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()

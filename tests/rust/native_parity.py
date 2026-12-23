"""Compare fresh, offline at-generation snapshots from the dedicated server and Rust."""

# The caller selects the trusted native CLI and game installation.
# ruff: file-ignore[suspicious-subprocess-import, subprocess-without-shell-equals-true, print]

import argparse
import json
import os
import re
import subprocess
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import NoReturn

from prepare_probe import prepare

CASES = json.loads(
    (Path(__file__).parents[1] / "worldgen/native_cases.json").read_text()
)
BUILD = CASES["target_build"]
MENU = json.loads(
    (
        Path(__file__).parents[2] / f"crates/dst-worldgen/src/vanilla/menu-{BUILD}.json"
    ).read_text()
)
FOREST = "SURVIVAL_TOGETHER"
CAVE = "DST_CAVE"
Launch = Callable[[str, str, list[str]], int]


@dataclass(frozen=True)
class Shard:
    seed: int
    preset: str
    overrides: dict[str, str]


@dataclass(frozen=True)
class Case:
    name: str
    shards: dict[str, Shard]
    menu: bool = False
    exhausted: bool = False


def cases() -> Iterator[Case]:
    cave = Shard(4827569, CAVE, {})
    for name, changes in (("defaults", {}), ("winter", {"season_start": "winter"})):
        yield Case(
            name, {"Master": Shard(694927, FOREST, changes), "Caves": cave}, menu=True
        )
    # Keep the known portal pair and its nonstandard directories for the Agent tests.
    yield Case(
        "two",
        {
            "surface": Shard(12346, FOREST, {"world_size": "small"}),
            "world-2": Shard(12347, CAVE, {"world_size": "small"}),
        },
        menu=True,
    )
    for index, row in enumerate(CASES["complete_worlds"], 1):
        shard = Shard(
            row["seed"],
            row["preset"],
            {"world_size": "small", "roads": "never", **row["overrides"]},
        )
        yield Case(
            f"world-{index:02}-{shard.seed}",
            {"Master": shard},
            exhausted=row.get("exhausted", False),
        )


def prepare_case(directory: Path, case: Case) -> Path:
    if case.name == "defaults":
        # Podman also needs a writable mount for the snapshots and the private Mods.
        (directory / "cluster/mods").mkdir(parents=True)
        return directory / "cluster"
    cluster = prepare(directory, len(case.shards))
    for index, (name, shard) in enumerate(case.shards.items()):
        folder = (cluster / ("surface" if index == 0 else "world-2")).rename(
            cluster / name
        )
        settings = f'settings_preset="{shard.preset}",' if case.menu else ""
        if not case.menu:
            # Only a partial preset merges with the explicit level in shardindex.lua.
            location, task = (
                ("cave", "cave_default")
                if shard.preset == CAVE
                else ("forest", "default")
            )
            (folder / "leveldataoverride.lua").write_text(
                f'return {{id="{shard.preset}",name="Probe",desc="",'
                f'location="{location}",'
                f'overrides={{task_set="{task}"}}}}\n'
            )
        values = ", ".join(
            f"{key}={json.dumps(value)}" for key, value in shard.overrides.items()
        )
        (folder / "worldgenoverride.lua").write_text(
            f'return {{override_enabled=true,worldgen_preset="{shard.preset}",'
            f"{settings}overrides={{{values}}}}}\n"
        )
    return cluster


def execute(fixture: Path, label: str, command: list[str]) -> int:
    with (
        (fixture / f"{label}.json").open("wb") as report,
        (fixture / f"{label}.log").open("wb") as log,
        subprocess.Popen(command, stdout=report, stderr=log) as process,
    ):
        try:
            return process.wait(timeout=240)
        except subprocess.TimeoutExpired:
            # The CLI drains its generation batch on SIGTERM. Popen waits on exit.
            process.terminate()
            raise


def unverified(root: Path, reason: str) -> NoReturn:
    write_result(
        root, {"status": "unverified", "target_build": BUILD, "reason": reason}
    )
    print(f"Generation parity unverified. {reason}", flush=True)
    raise SystemExit(2)


def write_result(fixture: Path, result: dict) -> None:
    (fixture / "map-comparison.json").write_text(json.dumps(result, indent=2) + "\n")


def check_attempts(game: dict, rust: dict, *, exhausted: bool) -> None:
    for observed in (game, rust):
        assert isinstance(observed, dict), observed
        assert all(type(n) is int and n >= 0 for n in observed.values()), observed
    tries = rust["finished_attempts"]
    assert 1 <= tries <= 5, rust
    assert rust == {
        "generate_new_calls": 1,
        "finished_attempts": tries,
        "retries": tries - 1,
        "exhausted_calls": int(exhausted),
        "outer_restarts": 0,
    }, rust
    if not exhausted:
        assert game == rust, (game, rust)
        return

    # The server restarts GenerateNew on exhaustion. The cutoff may interrupt one call.
    failures = game["exhausted_calls"]
    calls = game["generate_new_calls"]
    pending = calls - failures
    assert tries == 5, rust
    assert failures >= 1, game
    assert 0 <= pending <= 1, game
    assert calls - 1 <= game["outer_restarts"] <= failures, game
    extra = game["finished_attempts"] - 5 * failures
    assert 0 <= extra <= 4 * pending, game
    assert game["retries"] == 4 * failures + extra, game


def snapshot(root: Path, name: str, expected: Shard, shard: dict) -> Path:
    origin = shard["map"]["origin"]
    assert shard["requested_seed"] == expected.seed, shard
    assert origin["stage"] == "at_generation", origin
    assert origin["shard"] == name, origin
    assert str(origin["seed"]) == str(expected.seed), origin
    assert re.fullmatch(r"[0-9a-fA-F]{16}", origin["session"]), origin
    assert origin["snapshot_id"] >= 1, origin
    return (
        root
        / name
        / "save/session"
        / origin["session"]
        / f"{origin['snapshot_id']:010}"
    )


def check_fields(fields: dict, shard: Shard, session: str, menu: bool) -> None:
    meta = fields["meta"]
    assert meta["session_identifier"] == session, meta
    assert str(meta["seed"]) == str(shard.seed), meta
    assert meta["level_id"] == shard.preset, meta
    cave = shard.preset == CAVE
    assert fields["prefab"] == ("cave" if cave else "forest"), fields
    assert fields["name"] == ("Underground" if cave else "Together"), fields
    defaults = {
        "world_size": "default",
        "roads": "never" if cave else "default",
        "task_set": "cave_default" if cave else "default",
        "season_start": "default",
        "start_location": "caves" if cave else "default",
        "layout_mode": "RestrictNodesByKey" if cave else "LinkNodesByKeys",
        "wormhole_prefab": "tentacle_pillar" if cave else "wormhole",
    }
    if not cave:
        defaults.update(
            has_ocean=True,
            keep_disconnected_tiles=True,
            no_joining_islands=True,
            no_wormholes_to_disconnected_tiles=True,
        )
    if menu:
        defaults.update(MENU[fields["prefab"]])
        # All menu cases use a secondary cave. The master controls season lengths.
        if cave:
            for season in ("autumn", "winter", "spring", "summer"):
                del defaults[season]
        if "world_size" not in shard.overrides:
            assert fields["width"] == fields["height"] == 425, fields
    defaults.update(shard.overrides)
    assert defaults == fields["overrides"], fields
    seasons = defaults["season_start"]
    assert fields["season"] in (
        ["autumn"] if seasons == "default" else seasons.split("|")
    ), fields


def compare_generated(binary: Path, left: Path, right: Path) -> dict:
    result = subprocess.run(
        [binary, "--json", "map", "compare-generated", "--details", left, right],
        capture_output=True,
        check=False,
        timeout=60,
    )
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def compare_shard(
    binary: Path,
    cluster: Path,
    case: Case,
    name: str,
    game: dict,
    rust: dict,
    sessions: set[str],
) -> dict:
    shard = case.shards[name]
    left = snapshot(cluster / "game", name, shard, game)
    right = snapshot(cluster / "rust", name, shard, rust)
    assert right.name == "0000000002", right
    diff = compare_generated(binary, left, right)
    before, after = diff.pop("left"), diff.pop("right")
    for fields, path, report in ((before, left, game), (after, right, rust)):
        if str(fields["meta"].get("build_version")) != BUILD:
            unverified(cluster.parent.parent, f"{path} build differs from {BUILD}")
        check_fields(fields, shard, path.parent.name, case.menu)
        for dimension in ("width", "height"):
            assert fields[dimension] == report["map"][dimension], path
        world, companion = path.read_bytes(), json.dumps(fields["companion"])
        for session in sessions:
            assert world.count(session.encode()) == int(session == path.parent.name), (
                path
            )
            assert session not in companion, path
    check_attempts(game["attempts"], rust["attempts"], exhausted=False)
    return {
        "seed": shard.seed,
        "preset": shard.preset,
        "season": before["season"],
        "overrides": before["overrides"],
        "game_attempts": game["attempts"],
        "rust_attempts": rust["attempts"],
        "game_meta": before["companion"],
        "rust_meta": after["companion"],
        "meta_matches": bool(before["companion"])
        and before["companion"] == after["companion"],
        "differences": diff,
    }


def exhaustion(fixture: Path, label: str, case: Case) -> tuple[dict, dict]:
    diagnostic = (fixture / f"{label}.log").read_text().strip().rpartition("\n")[2]
    error = json.loads(diagnostic)["error"]
    details = error["details"]
    counts, records = details["attempts_by_shard"], details["exhaustion_by_shard"]
    assert details.keys() == {"attempts_by_shard", "exhaustion_by_shard"}, error
    assert counts.keys() == records.keys() == case.shards.keys(), error
    shard = case.shards["Master"]
    record = {"prefabswaps_start": None, **records["Master"]}
    reason = record["reason"]
    if not reason or record["build_version"] != BUILD:
        raise ValueError(label)
    if label == "map-generate":
        assert error["code"] == "timeout", error
        assert (
            "native generation timed out while waiting for AtGeneration"
            in error["message"]
        ), error
    else:
        assert error["code"] == "unknown", error
        prefix = f"world generation rejected all five attempts for seed {shard.seed}"
        assert f"{prefix}: {reason}" in error["message"], error
    expected = {
        "seed": shard.seed,
        "id": shard.preset,
        "task_set": "cave_default" if shard.preset == CAVE else "default",
        "season_start": "default",
        "prefabswaps_start": None,
        **shard.overrides,
    }
    assert all(record[key] == value for key, value in expected.items()), record
    return counts["Master"], record


def check_pair(binary: Path, cluster: Path, case: Case) -> dict:
    fixture = cluster.parent
    if case.exhausted:
        for engine in ("game", "rust"):
            assert not (cluster / engine).exists(), engine
        try:
            game, native = exhaustion(fixture, "map-generate", case)
            rust, generated = exhaustion(fixture, "map-rust", case)
        except (KeyError, OSError, TypeError, ValueError) as error:
            return {
                "status": "unverified",
                "reason": f"Missing exhaustion evidence: {error}",
            }
        assert native == generated, (native, generated)
        check_attempts(game, rust, exhausted=True)
        return {
            "status": "matched",
            "exhausted": True,
            "rejection": native,
            "game_attempts": game,
            "rust_attempts": rust,
        }
    game, rust = (
        json.loads((fixture / f"{label}.json").read_text())["shards"]
        for label in ("map-generate", "map-rust")
    )
    assert game.keys() == rust.keys() == case.shards.keys(), (game.keys(), rust.keys())
    builds = {
        engine: [
            str(shard["map"]["origin"].get("build_version")) for shard in data.values()
        ]
        for engine, data in (("game", game), ("rust", rust))
    }
    if any(value != BUILD for values in builds.values() for value in values):
        unverified(fixture.parent, f"Expected build {BUILD}, got {builds}")
    sessions = set()
    for name in case.shards:
        pair = {engine[name]["map"]["origin"]["session"] for engine in (game, rust)}
        if len(pair) == 2:
            sessions.update(pair)
    shards = {
        name: compare_shard(
            binary, cluster, case, name, game[name], rust[name], sessions
        )
        for name in case.shards
    }
    matched = all(
        data["meta_matches"] and data["differences"] == {"sections": [], "prefabs": []}
        for data in shards.values()
    )
    return {
        "status": "matched" if matched else "mismatch",
        "game_build": BUILD,
        "rust_build": BUILD,
        "shards": shards,
    }


def run_matrix(
    binary: Path,
    root: Path,
    launch: Launch,
    install: Path,
    *,
    mount: Path | None = None,
    concurrency: int = 1,
) -> dict:
    if not __debug__:
        unverified(root, "Python assertions must be enabled")

    def run(case: Case) -> tuple[str, str]:
        fixture = root / case.name
        cluster = prepare_case(fixture, case)
        target = mount or cluster
        seeds = {name: shard.seed for name, shard in case.shards.items()}
        generate = [
            "--json",
            "map",
            "generate",
            "--stage",
            "at-generation",
            "--seeds",
            json.dumps(seeds),
        ]
        if case.name != "defaults":
            generate.extend(["--source", str(target)])
        game = [
            *generate,
            "--engine",
            "game",
            "--install",
            str(install),
            "--timeout",
            "30" if case.exhausted else "180",
            "--snapshots",
            str(target / "game"),
        ]
        rust = [*generate, "--engine", "rust", "--snapshots", str(target / "rust")]
        if case.name == "two":
            rust.extend(["--playable", str(target / "playable")])
        try:
            codes = (
                launch(case.name, "map-generate", game),
                launch(case.name, "map-rust", rust),
            )
            assert codes == ((1, 1) if case.exhausted else (0, 0)), (
                "engine exit codes",
                codes,
            )
            result = check_pair(binary, cluster, case)
        except (
            AssertionError,
            KeyError,
            OSError,
            ValueError,
            TypeError,
            subprocess.SubprocessError,
        ) as error:
            result = {"status": "mismatch", "reason": str(error)}
        write_result(fixture, {**result, "seeds": seeds})
        print(case.name, result["status"], result.get("reason", ""), flush=True)
        return case.name, result["status"]

    matrix = cases()
    name, status = run(next(matrix))
    outcomes = {name: status}
    with ThreadPoolExecutor(max_workers=concurrency) as pool:
        outcomes.update(pool.map(run, matrix))
    status = "matched"
    if "unverified" in outcomes.values():
        status = "unverified"
    if "mismatch" in outcomes.values():
        status = "mismatch"
    summary = {
        "status": status,
        "target_build": BUILD,
        "cases": outcomes,
    }
    write_result(root, summary)
    if status != "matched":
        raise SystemExit(2 if status == "unverified" else 1)
    return summary


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--install", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--concurrency", type=int, default=1)
    args = parser.parse_args()
    if args.concurrency < 1:
        parser.error("--concurrency must be positive")
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    binary = args.binary.resolve()
    if args.install is None:
        unverified(root, "Provide the local dedicated server with --install")
    install = args.install.resolve()
    try:
        build = (install / "version.txt").read_text().strip()
    except (OSError, UnicodeError) as error:
        unverified(root, str(error))
    if build != BUILD:
        unverified(root, f"Game build {build!r} differs from {BUILD}")
    game = install / "bin64/dontstarve_dedicated_server_nullrenderer_x64"
    for path in (binary, game, install / "data/databundles/scripts.zip"):
        if not path.is_file() or not os.access(
            path, os.R_OK if path.suffix == ".zip" else os.X_OK
        ):
            unverified(root, f"Unavailable {path}")

    def launch(room: str, label: str, arguments: list[str]) -> int:
        return execute(root / room, label, [str(binary), *arguments])

    run_matrix(binary, root, launch, install, concurrency=args.concurrency)


if __name__ == "__main__":
    main()

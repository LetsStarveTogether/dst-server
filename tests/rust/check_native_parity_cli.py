"""Exercise the acceptance checks with tiny synthetic records, without starting DST."""

import json
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises, run_cli
from native_parity import BUILD, CAVE, Case, Shard, cases, check_pair, prepare_case

COUNTS = {
    "generate_new_calls": 1,
    "finished_attempts": 5,
    "retries": 4,
    "exhausted_calls": 0,
    "outer_restarts": 0,
}
WORLD = """return {
meta={session_identifier="SESSION",build_version="BUILD",seed=0,level_id="DST_CAVE"},
world_network={persistdata={seasons={season="autumn"}}},
ents={wormhole={{id=1,refs={2}},{id=2,refs={1}}}},
map={name="Underground",prefab="cave",width=1,height=1,tiles="VlJTTgABAAAAAQA=",
topology={ids={},overrides={world_size="small",roads="never",season_start="default",
task_set="cave_default",start_location="caves",layout_mode="RestrictNodesByKey",
wormhole_prefab="tentacle_pillar"}}}}
""".replace("BUILD", BUILD)


def sample(cluster: Path, engine: str, session: str, name: str = "Master") -> Path:
    world = cluster / engine / name / "save/session" / session / "0000000002"
    world.parent.mkdir(parents=True)
    world.write_text(WORLD.replace("SESSION", session))
    world.with_suffix(".meta").write_bytes(b"return {clock={},seasons={}}\0")
    origin = {
        "build_version": BUILD,
        "seed": 0,
        "shard": name,
        "stage": "at_generation",
        "session": session,
        "snapshot_id": 2,
    }
    shard = {
        "map": {"origin": origin, "width": 1, "height": 1},
        "attempts": COUNTS,
        "requested_seed": 0,
    }
    report = cluster.parent / (
        "map-generate.json" if engine == "game" else "map-rust.json"
    )
    data = json.loads(report.read_text()) if report.exists() else {"shards": {}}
    data["shards"][name] = shard
    report.write_text(json.dumps(data))
    return world


def check_worlds(binary: Path, root: Path) -> None:
    cluster = root / "case/cluster"
    case = Case("case", {"Master": Shard(0, CAVE, {"world_size": "small"})})
    sample(cluster, "game", "0123456789ABCDEF")
    world = sample(cluster, "rust", "FEDCBA9876543210")
    world.with_suffix(".meta").write_text("return {seasons={},clock={}}")
    assert check_pair(binary, cluster, case)["status"] == "matched"
    original = world.read_text()
    world.write_text(original.replace("refs={2}", "refs={1}"))
    diff = check_pair(binary, cluster, case)
    assert diff["status"] == "mismatch"
    assert diff["shards"]["Master"]["differences"]["prefabs"] == ["wormhole"]
    world.write_text(original.replace("autumn", "winter"))
    with assert_raises(AssertionError):
        check_pair(binary, cluster, case)
    world.write_text(original)
    world.with_suffix(".meta").unlink()
    assert check_pair(binary, cluster, case)["status"] == "mismatch"

    world.with_suffix(".meta").write_text("return {clock={},seasons={}}")
    case.shards["Lower"] = case.shards["Master"]
    other = (
        sample(cluster, "game", "AAAABBBBCCCCDDDD", "Lower"),
        sample(cluster, "rust", "1111222233334444", "Lower"),
    )
    assert check_pair(binary, cluster, case)["status"] == "matched"
    for path in other:
        path.with_suffix(".meta").write_text(
            'return {clock={owner="0123456789ABCDEF"},seasons={}}'
        )
    with assert_raises(AssertionError):
        check_pair(binary, cluster, case)

    for path in other:
        path.with_suffix(".meta").write_text("return {clock={},seasons={}}")
    for old, new in (
        ("Underground", "Together"),
        ("id=1", 'id=1,owner="0123456789ABCDEF"'),
    ):
        for path in other:
            path.write_text(
                WORLD.replace("SESSION", path.parent.name).replace(old, new)
            )
        with assert_raises(AssertionError):
            check_pair(binary, cluster, case)


def check_exhaustion(binary: Path, root: Path) -> None:
    forest, cave = (case for case in cases() if case.exhausted)
    cluster = prepare_case(root / forest.name, forest)
    assert (cluster / "Master/leveldataoverride.lua").is_file()
    assert (
        "settings_preset" not in (cluster / "Master/worldgenoverride.lua").read_text()
    )
    exhausted = {**COUNTS, "exhausted_calls": 1}
    restarted = {**exhausted, "generate_new_calls": 2, "outer_restarts": 1}
    reason = "missing required prefab [charlie_stage_post]! Expected 1, got 0"
    record = {
        "seed": 4319701,
        "id": "SURVIVAL_TOGETHER",
        "world_size": "small",
        "roads": "default",
        "task_set": "default",
        "season_start": "default",
        "build_version": BUILD,
        "reason": reason,
    }

    def log(label: str, code: str, message: str, counts: dict) -> None:
        details = {
            "attempts_by_shard": counts,
            "exhaustion_by_shard": {"Master": record},
        }
        error = {"code": code, "message": message, "details": details}
        (cluster.parent / f"{label}.log").write_text(json.dumps({"error": error}))

    timeout = "native generation timed out while waiting for AtGeneration"
    log("map-generate", "timeout", timeout, {"Master": restarted})
    log(
        "map-rust",
        "unknown",
        f"world generation rejected all five attempts for seed 4319701: {reason}",
        {"Master": exhausted},
    )
    assert check_pair(binary, cluster, forest)["status"] == "matched"
    with assert_raises(AssertionError):
        check_pair(binary, cluster, cave)
    for counts in ({"Master": COUNTS}, {"Master": restarted, "extra": restarted}):
        log("map-generate", "timeout", timeout, counts)
        with assert_raises(AssertionError):
            check_pair(binary, cluster, forest)
    log("map-generate", "timeout", "unrelated", {"Master": restarted})
    with assert_raises(AssertionError):
        check_pair(binary, cluster, forest)
    log("map-generate", "timeout", timeout, {"Master": restarted})
    log("map-rust", "internal", "unrelated", {"Master": exhausted})
    with assert_raises(AssertionError):
        check_pair(binary, cluster, forest)
    del record["reason"]
    log("map-generate", "timeout", timeout, {"Master": restarted})
    assert check_pair(binary, cluster, forest)["status"] == "unverified"


def main(binary: Path, root: Path) -> None:
    check_worlds(binary, root)
    check_exhaustion(binary, root)
    for name in ("missing", "different"):
        install, output = root / name, root / f"{name}-output"
        if name == "different":
            install.mkdir()
            (install / "version.txt").write_text("1\n")
        result = run_cli([
            sys.executable,
            str(Path(__file__).with_name("native_parity.py")),
            "--binary",
            str(binary),
            "--install",
            str(install),
            "--output",
            str(output),
        ])
        assert result.returncode == 2, result
        assert (
            json.loads((output / "map-comparison.json").read_text())["status"]
            == "unverified"
        )


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        main(Path(sys.argv[1]), Path(directory))

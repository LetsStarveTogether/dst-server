"""Capture or hash native terrain from the first attempt in a private room."""

import argparse
import hashlib
import json
import struct
import sys
from pathlib import Path
from zipfile import ZipFile

PHASES = {
    "convert": "WorldSim:ConvertToTileMap(min_size)",
    "separate": "WorldSim:SeparateIslands()",
    "force": "WorldSim:ForceConnectivity(join_islands, false, WORLD_TILES.ROCKY)",
}
CLEANUP = {
    "single": "WorldSim:ReplaceSingleNonLandTiles()",
    "clear": "WorldSim:ClearSafeFromDisconnect()",
}
SAMPLER = """
local function report_terrain(stage)
    local width, height = WorldSim:GetWorldSize()
    print("WG_TERRAIN", stage, "size", width, height)
    for y = 0, height - 1 do
        local runs = {}
        local tile, count = WorldSim:GetTile(0, y), 1
        for x = 1, width - 1 do
            local next_tile = WorldSim:GetTile(x, y)
            if next_tile == tile then
                count = count + 1
            else
                runs[#runs + 1] = tile .. ":" .. count
                tile, count = next_tile, 1
            end
        end
        runs[#runs + 1] = tile .. ":" .. count
        print("WG_TERRAIN", stage, y, table.concat(runs, ","))
    end
end
"""


def patch(bundle: Path, *, cleanup: bool = False) -> str:
    with ZipFile(bundle) as archive:
        source = archive.read("scripts/map/forest_map.lua").decode()
    for stage, call in (CLEANUP if cleanup else PHASES).items():
        assert source.count(call) == 1, f"Verify {stage} in the original game scripts"
        observed = f'{call}\n    report_terrain("{stage}")'
        if stage == "single":
            observed = f'report_terrain("ground")\n    {observed}'
        source = source.replace(call, observed)
    return SAMPLER + source


def summary(log: Path, *, cleanup: bool = False) -> dict[str, int | str]:
    stages = ("ground", *CLEANUP) if cleanup else tuple(PHASES)
    return grid_hashes(log, stages)


def grid_hashes(log: Path, stages: tuple[str, ...]) -> dict[str, int | str]:
    side, grids = terrain_grids(log, stages)
    return {
        "side": side,
        **{
            f"{stage}_tiles_sha256": hashlib.sha256(grid).hexdigest()
            for stage, grid in grids.items()
        },
    }


def terrain_grids(log: Path, stages: tuple[str, ...]) -> tuple[int, dict[str, bytes]]:
    phases: dict[str, list[list[str]]] = {stage: [] for stage in stages}
    for line in log.read_text(encoding="utf-8").splitlines():
        _, marker, payload = line.partition("]: WG_TERRAIN\t")
        if marker:
            stage, *values = payload.strip().split("\t")
            if stage not in phases:
                continue
            if stage == stages[0] and values[0] == "size" and phases[stage]:
                break
            phases[stage].append(values)
    grids: dict[str, bytes] = {}
    side = 0
    for stage, rows in phases.items():
        assert rows, f"Missing {stage} in {log}"
        assert rows[0][0] == "size"
        width, height = map(int, rows[0][1:3])
        assert width == height == len(rows) - 1
        if grids:
            assert side == width
        side = width
        grid = bytearray()
        for y, (index, runs) in enumerate(rows[1:]):
            assert y == int(index)
            row = bytearray()
            for run in runs.split(","):
                tile, count = map(int, run.split(":"))
                row.extend(struct.pack("<H", tile) * count)
            assert len(row) == width * 2
            grid.extend(row)
        grids[stage] = bytes(grid)
    return side, grids


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("patch", "hash"))
    parser.add_argument(
        "path", type=Path, help="game's scripts.zip or shard server_log.txt"
    )
    parser.add_argument(
        "--cleanup",
        action="store_true",
        help="sample the terrain before and after ground cleanup",
    )
    args = parser.parse_args()
    if args.mode == "patch":
        sys.stdout.write(patch(args.path, cleanup=args.cleanup))
    else:
        sys.stdout.write(
            json.dumps(summary(args.path, cleanup=args.cleanup), indent=2) + "\n"
        )

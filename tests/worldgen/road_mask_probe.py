"""Sample the native mapping from road paths to tiles and flags on a private surface."""

import argparse
import base64
import hashlib
import json
import sys
from pathlib import Path
from struct import iter_unpack
from zipfile import ZipFile

from terrain_probe import SAMPLER, terrain_grids

DRAW = "WorldSim:DrawRoads(join_islands, WORLD_TILES.DIRT)"
FORCE = "WorldSim:ForceConnectivity(join_islands, false, WORLD_TILES.ROCKY)"
OWNERS = "WorldSim:CreateNodeIdTileMap(save.map.topology.ids)"
TERMINAL = """
local _, flags = WorldSim:GetEncodedMap(join_islands)
for start = 1, #flags, 768 do
    print("WG_ROAD_PACK", start, flags:sub(start, start + 767))
end
print("WG_ROAD_MASK_END")
"""


def patch(bundle: Path, keep_roads: bool) -> str:
    with ZipFile(bundle) as archive:
        source = archive.read("scripts/map/forest_map.lua").decode()
    for anchor in (FORCE, DRAW, OWNERS):
        assert source.count(anchor) == 1
    source = source.replace(FORCE, FORCE + '\n    report_terrain("force")')
    draw = DRAW if keep_roads else ""
    source = source.replace(
        DRAW, f'report_terrain("before")\n    {draw}\n    report_terrain("after")'
    )
    # First finish building the node grid. Native encoding can repair terrain.
    return SAMPLER + source.replace(OWNERS, OWNERS + "\n" + TERMINAL)


def flags(log: Path) -> bytes:
    chunks = bytearray()
    for line in log.read_text(encoding="utf-8").splitlines():
        if "]: WG_ROAD_MASK_END" in line:
            break
        _, match, row = line.partition("]: WG_ROAD_PACK\t")
        if match:
            start, data = row.strip().split("\t")
            assert int(start) == len(chunks) + 1
            chunks.extend(data.encode("ascii"))
    encoded = base64.b64decode(chunks, validate=True)
    assert encoded.startswith(b"VRSN")
    return encoded[9:]


def result(before: Path, after: Path, mask: Path | None) -> dict[str, int | str]:
    stages = ("force", "before", "after")
    side, plain = terrain_grids(before, stages)
    painted_side, painted = terrain_grids(after, stages)
    assert side == painted_side
    assert plain["force"] == plain["before"] == plain["after"] == painted["before"]
    assert painted["force"] == painted["before"]
    original, drawn = flags(before), flags(after)
    assert len(original) == 2 * side**2
    assert len(drawn) == len(original)
    road_cells = bytearray()
    for (a,), (b,) in zip(
        iter_unpack("<H", original), iter_unpack("<H", drawn), strict=True
    ):
        assert b & ~0x2000 == a
        road_cells.append(bool(b & 0x2000))
    if mask:
        mask.write_bytes(road_cells)
    return {
        "side": side,
        **{
            f"{stage}_tiles_sha256": hashlib.sha256(grid).hexdigest()
            for stage, grid in painted.items()
        },
        "before_tiledata_sha256": hashlib.sha256(original).hexdigest(),
        "after_tiledata_sha256": hashlib.sha256(drawn).hexdigest(),
        "road_mask_sha256": hashlib.sha256(road_cells).hexdigest(),
        "road_tiles": sum(road_cells),
        "changed_terrain_tiles": sum(
            a != b
            for a, b in zip(
                iter_unpack("<H", painted["before"]),
                iter_unpack("<H", painted["after"]),
                strict=True,
            )
        ),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    generate = commands.add_parser("patch", help="emit the private forest_map.lua")
    generate.add_argument("bundle", type=Path)
    generate.add_argument("phase", choices=("without", "with"))
    compare = commands.add_parser(
        "compare", help="compare two runs with identical seeds"
    )
    compare.add_argument("without", type=Path)
    compare.add_argument("with_roads", type=Path)
    compare.add_argument(
        "--mask", type=Path, help="write one byte per tile in row order"
    )
    args = parser.parse_args()
    if args.command == "patch":
        sys.stdout.write(patch(args.bundle, args.phase == "with"))
    else:
        sys.stdout.write(
            json.dumps(result(args.without, args.with_roads, args.mask)) + "\n"
        )

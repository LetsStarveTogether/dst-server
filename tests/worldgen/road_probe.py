"""Observe road control points and the final saved roads on a private server."""

import argparse
import hashlib
import json
import struct
import sys
from pathlib import Path
from zipfile import ZipFile

PROBE = """
local function report_road(index, weight, xs, ys)
    local out = {}
    for j = 1, #xs do
        out[j] = string.format("%.17g,%.17g", xs[j], ys[j])
    end
    print("WG_ROAD", index, weight, table.concat(out, ";"))
end
"""

RAW = """
local count = WorldSim:GetRoad(0, join_islands)
print("WG_ROAD_SIZE", map_width, count)
for i = 0, count - 1 do
    local _, weight, xs, ys = WorldSim:GetRoad(i, join_islands)
    report_road(i, weight, xs, ys)
end
print("WG_ROAD_END")
"""

SAVED = """
for i, road in pairs(save.map.roads) do
    local xs, ys = {}, {}
    for j = 2, #road do xs[j-1], ys[j-1] = road[j][1], road[j][2] end
    report_road(i, road[1], xs, ys)
end
print("WG_ROAD_END")
"""


def patch(bundle: Path, saved: bool) -> str:
    with ZipFile(bundle) as archive:
        source = archive.read("scripts/map/forest_map.lua").decode()
    if saved:
        threshold = "local min_road_length = math.random(3,5)"
        assert source.count(threshold) == 1
        source = source.replace(
            threshold,
            threshold + '\nprint("WG_ROAD_SIZE", map_width, min_road_length)',
        )
        anchor, observe = 'print("Done "..prefab.." map gen!")', SAVED
    else:
        anchor, observe = "WorldSim:DrawRoads(join_islands, WORLD_TILES.DIRT)", RAW
    assert source.count(anchor) == 1
    return PROBE + source.replace(anchor, anchor + "\n" + observe)


def summary(log: Path, saved: bool) -> dict[str, int | str]:
    paths = {}
    side, extra = 0, 0
    for line in log.read_text(encoding="utf-8").splitlines():
        _, found, row = line.partition("]: WG_ROAD")
        if not found:
            continue
        tag, *data = row.rstrip().split("\t")
        if tag == "_SIZE":
            side, extra = map(int, data)
        elif tag == "":
            i, weight, coords = data
            points = [tuple(map(float, v.split(","))) for v in coords.split(";")]
            paths[int(i)] = float(weight), points
        elif tag == "_END":
            break
    assert side > 0
    assert paths
    digest = hashlib.sha256()
    digest.update(struct.pack("<I", side))
    for i, (weight, points) in sorted(paths.items()):
        digest.update(struct.pack("<IdI", i, weight, len(points)))
        for point in points:
            digest.update(struct.pack("<dd" if saved else "<ff", *point))
    result = {
        "side": side,
        "roads": len(paths),
        "points": sum(len(p) for _, p in paths.values()),
        "sha256": digest.hexdigest(),
    }
    if saved:
        result["minimum"] = extra
    else:
        assert len(paths) == extra
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("patch", "hash"))
    parser.add_argument(
        "path", type=Path, help="stock scripts.zip or the room server log"
    )
    parser.add_argument(
        "--saved", action="store_true", help="observe the saved road table"
    )
    args = parser.parse_args()
    if args.mode == "patch":
        sys.stdout.write(patch(args.path, args.saved))
    else:
        sys.stdout.write(json.dumps(summary(args.path, args.saved)) + "\n")

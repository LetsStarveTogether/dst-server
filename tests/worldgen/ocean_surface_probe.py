"""Capture first-attempt terrain and all entity groups just after the monkey docks."""

import argparse
import hashlib
import json
import struct
import sys
from collections import defaultdict
from pathlib import Path
from zipfile import ZipFile

from terrain_probe import SAMPLER, grid_hashes

CALL = "MonkeyIsland_GenerateDocks(WorldSim, entities, map_width, map_height)"
RECORD = """
        report_terrain("ocean")
        local encode = require("json").encode
        for name, group in pairs(entities) do
            for i, e in ipairs(group) do
                print("WG_SURFACE_ENTITY", name, i,
                      string.format("%.17g", e.x), string.format("%.17g", e.z),
                      encode(e))
            end
        end
        print("WG_SURFACE_END")
"""


def patch(bundle: Path) -> str:
    with ZipFile(bundle) as original:
        source = original.read("scripts/map/forest_map.lua").decode()
    assert source.count(CALL) == 1, "Verify the dock call in the game scripts"
    return SAMPLER + source.replace(CALL, CALL + RECORD)


def summary(log: Path) -> dict[str, int | str]:
    result = grid_hashes(log, ("ocean",))
    groups: defaultdict[str, list[bytes]] = defaultdict(list)
    for line in log.read_text(encoding="utf-8").splitlines():
        if "]: WG_SURFACE_END" in line:
            break
        _, marker, payload = line.partition("]: WG_SURFACE_ENTITY\t")
        if marker:
            name, index, x, z, raw = payload.strip().split("\t")
            fields = json.loads(raw)
            del fields["x"], fields["z"]
            assert len(groups[name]) + 1 == int(index)
            coords = (struct.pack(">d", float(v)).hex() for v in (x, z))
            props = json.dumps(
                fields, ensure_ascii=False, sort_keys=True, separators=(",", ":")
            )
            groups[name].append(("\t".join((name, *coords, props)) + "\n").encode())
    else:
        msg = "The first ocean sample did not finish"
        raise ValueError(msg)
    digest = hashlib.sha256()
    for name in sorted(groups):
        for row in groups[name]:
            digest.update(row)
    result.update(
        prefab_groups=len(groups),
        entities=sum(map(len, groups.values())),
        entities_sha256=digest.hexdigest(),
    )
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("patch", "hash"))
    parser.add_argument(
        "path", type=Path, help="stock scripts.zip or a shard server_log.txt"
    )
    args = parser.parse_args()
    if args.mode == "patch":
        sys.stdout.write(patch(args.path))
    else:
        sys.stdout.write(json.dumps(summary(args.path), indent=2) + "\n")

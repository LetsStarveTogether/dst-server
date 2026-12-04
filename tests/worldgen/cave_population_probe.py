"""Observe custom room tiles and entities in a small DST_CAVE world."""

import argparse
import hashlib
import json
import sys
from pathlib import Path
from zipfile import ZipFile

from terrain_probe import SAMPLER, terrain_grids

ADD_ENTITY = """
local function record_entity(node, prefab, xs, ys, i, entities, ...)
    local count = entities[prefab] and #entities[prefab] or 0
    node:AddEntity(prefab, xs, ys, i, entities, ...)
    if entities[prefab] and #entities[prefab] > count then
        local saved = entities[prefab][#entities[prefab]]
        print("CAVE_CUSTOM_ENTITY", prefab, string.format("%.2f",saved.x),
              string.format("%.2f",saved.z))
    end
end
"""
OCCUPANCY = """
local function read_cell(x,y)
    return WorldSim:GetTile(x,y)*2 + (WorldSim:IsTileReserved(x,y) and 1 or 0)
end
"""
RNG = 'print("CAVE_STAGE_WORD", string.format("%.0f", math.random()*4294967295))'


def patch(bundle: Path, mode: str) -> str:
    script = "room_functions" if mode == "entities" else "forest_map"
    with ZipFile(bundle) as archive:
        source = (
            archive.read(f"scripts/map/{script}.lua").decode().replace("\r\n", "\n")
        )
    if mode == "entities":
        if source.count("data.node:AddEntity(") != 2:
            message = "Verify the stock custom room entity writes"
            raise ValueError(message)
        return ADD_ENTITY + source.replace(
            "data.node:AddEntity(", "record_entity(data.node,"
        )
    code = OCCUPANCY + SAMPLER.replace("WorldSim:GetTile", "read_cell")
    anchor = 'print("Encoding...")'
    if source.count(anchor) != 1:
        message = f"Verify the stock cave observation at {anchor!r}"
        raise ValueError(message)
    return code + source.replace(anchor, f'{anchor}\nreport_terrain("custom")\n{RNG}')


def summary(log: Path) -> dict[str, str | int]:
    _, stages = terrain_grids(log, ("custom",))
    digest = hashlib.sha256()
    count = 0
    for line in log.read_text(encoding="utf-8").splitlines():
        msg = line.partition("]: ")[2].rstrip()
        tag, _, fields = msg.partition("\t")
        if tag == "CAVE_CUSTOM_ENTITY":
            digest.update((fields + "\n").encode())
            count += 1
        elif tag == "CAVE_STAGE_WORD":
            return {
                "tiles_reserved_sha256": hashlib.sha256(stages["custom"]).hexdigest(),
                "entities": count,
                "entities_sha256": digest.hexdigest(),
                "next_word": int(fields),
            }
    message = "No complete cave room callbacks were observed"
    raise ValueError(message)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("entities", "custom", "summary"))
    parser.add_argument("source", type=Path)
    args = parser.parse_args()
    if args.mode == "summary":
        sys.stdout.write(json.dumps(summary(args.source)) + "\n")
    else:
        sys.stdout.write(patch(args.source, args.mode))

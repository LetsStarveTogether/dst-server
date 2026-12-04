"""Observe normal room population in a private stock 763928 scripts bundle."""

import argparse
import hashlib
import json
import struct
import sys
from pathlib import Path
from zipfile import ZipFile

NODE_POINTS = "local area = #points_x"
SAVE_ENTITY = "\n\ttable.insert(entitiesOut[prefab], save_data)"
FINISH = (
    "topology_save.root:PopulateVoronoi(SpawnFunctions, entities, "
    "map_width, map_height, translated_prefabs, save.map.generated.densities)"
)

PROPERTY = """
local function population_data(value)
    if type(value) == "string" then return string.format("%q",value) end
    if type(value) ~= "table" then return tostring(value) end
    local keys, entries = {}, {}
    for key in pairs(value) do keys[#keys+1] = key end
    table.sort(keys)
    for _,key in ipairs(keys) do
        entries[#entries+1] = string.format("%q",key)..":"..population_data(value[key])
    end
    return "{"..table.concat(entries,",").."}"
end
"""

ENTITY = """
    if population_site then
        local data = save_data.data
        local stage = data and data.growable and data.growable.stage
        local state = stage or (data and population_data(data)) or "-"
        print("POPULATION_ENTITY", prefab, string.format("%.2f",x),
              string.format("%.2f",y), state)
    end"""

DENSITIES = """
    for room, entries in pairs(save.map.generated.densities) do
        print("POP_DENSITY_ROOM", room)
        for prefab, amount in pairs(entries) do
            print("POP_DENSITY", room, prefab, string.format("%.17g", amount))
        end
    end
    print("POP_DENSITIES_END")
"""

EXIT = """
local natural_population = Node.PopulateVoronoi
function Node:PopulateVoronoi(...)
    natural_population(self,...)
    population_site = nil
end

"""


def replace_once(text: str, anchor: str, replacement: str) -> str:
    if text.count(anchor) != 1:
        message = f"Verify the stock game observation point at {anchor!r}"
        raise ValueError(message)
    return text.replace(anchor, replacement)


def observe(bundle: Path, stage: str) -> str:
    script = "graphnode" if stage == "rooms" else "forest_map"
    with ZipFile(bundle) as archive:
        source = (
            archive.read(f"scripts/map/{script}.lua").decode().replace("\r\n", "\n")
        )
    if stage == "densities":
        return replace_once(source, FINISH, FINISH + DENSITIES)
    if stage == "finish":
        # Only this terminal oracle draws an extra word after all rooms have finished.
        return replace_once(
            source,
            FINISH,
            FINISH
            + '\n    print("POPULATION_END", '
            + 'string.format("%.0f", math.random()*4294967295))',
        )
    before, after = source.split("function Node:PopulateChildren(", 1)
    before = replace_once(before, SAVE_ENTITY, SAVE_ENTITY + ENTITY)
    before = replace_once(
        before,
        NODE_POINTS,
        NODE_POINTS
        + "\n    population_site = self.id\n"
        + '    print("POPULATION_ROOM", self.id, area)',
    )
    return (
        "local population_site\n"
        + PROPERTY
        + before
        + EXIT
        + "function Node:PopulateChildren("
        + after
    )


def summary(log: Path) -> dict[str, str | int]:
    digest = hashlib.sha256()
    rooms = entities = 0
    for line in log.read_text(encoding="utf-8").splitlines():
        _, _, row = line.partition("]: POPULATION_")
        if not row:
            continue
        kind, *fields = row.rstrip().split("\t")
        if kind == "END":
            return {
                "rooms": rooms,
                "entities": entities,
                "sha256": digest.hexdigest(),
                "next_word": int(fields[0]),
            }
        if kind == "ROOM":
            rooms += 1
        elif kind == "ENTITY":
            entities += 1
        else:
            continue
        digest.update(("\t".join([kind, *fields]) + "\n").encode())
    message = "No completed room population was observed"
    raise ValueError(message)


def density_summary(log: Path) -> dict[str, str | int]:
    rooms: dict[str, dict[str, float]] = {}
    for line in log.read_text(encoding="utf-8").splitlines():
        _, marker, raw = line.partition("]: POP_")
        if not marker:
            continue
        kind, *fields = raw.rstrip().split("\t")
        if kind == "DENSITY_ROOM":
            rooms[fields[0]] = {}
        elif kind == "DENSITY":
            room, prefab, amount = fields
            rooms[room][prefab] = float(amount)
        elif kind == "DENSITIES_END":
            digest = hashlib.sha256()
            for room, entries in sorted(rooms.items()):
                digest.update(f"ROOM\t{room}\n".encode())
                for prefab, amount in sorted(entries.items()):
                    bits = struct.pack(">d", amount).hex()
                    digest.update(f"{prefab}\t{bits}\n".encode())
            return {"rooms": len(rooms), "density_sha256": digest.hexdigest()}
    message = "No complete room density table was observed"
    raise ValueError(message)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "action", choices=("rooms", "finish", "densities", "summary", "density-summary")
    )
    parser.add_argument(
        "source", type=Path, help="stock scripts.zip, or server_log.txt for summary"
    )
    args = parser.parse_args()
    if args.action in {"summary", "density-summary"}:
        render = summary if args.action == "summary" else density_summary
        sys.stdout.write(json.dumps(render(args.source)) + "\n")
    else:
        sys.stdout.write(observe(args.source, args.action))

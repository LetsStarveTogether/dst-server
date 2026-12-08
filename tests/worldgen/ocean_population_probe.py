"""Observe ordinary entities after each water type places its layouts."""

import argparse
import hashlib
import json
import sys
from pathlib import Path

from probe_common import lua_rle_loop, read_script, replace_once, tagged_lines

BEGIN = """
    local saved_random = math.random
    local saved_emit = PopulateWorld_AddEntity
    local draws, first_unit = 0, true
    print("OCEAN_POP_ROOM", populating_tile, width, tostring(world_gen_choices ~= nil))
    math.random = function(...)
        local value = saved_random(...)
        draws = draws + 1
        if first_unit and select("#", ...) == 0 then
            print("OCEAN_POP_DRAW", draws, string.format("%.0f", value * 4294967295))
            first_unit = false
        end
        return value
    end
    PopulateWorld_AddEntity = function(prefab, ...)
        saved_emit(prefab, ...)
        local e = entitiesOut[prefab][#entitiesOut[prefab]]
        print("OCEAN_POP_ENTITY", prefab, string.format("%.2f", e.x),
                string.format("%.2f", e.z))
    end
"""

INPUT = "\n" + lua_rle_loop(
    "(world:GetTile(x, y) == populating_tile "
    "and (world:IsTileReserved(x, y) and 2 or 1) or 0)",
    '"OCEAN_POP_GRID"',
)

END = """
    math.random = saved_random
    PopulateWorld_AddEntity = saved_emit
    print("OCEAN_POP_DONE", populating_tile, draws)
"""


def patch(bundle: Path, *, grids: bool) -> str:
    source = read_script(bundle, "scripts/map/ocean_gen.lua", normalize_newlines=True)
    start = "\tif water_contents.countprefabs ~= nil then"
    end = "\tfor prefab, num in pairs(setpiece_prefab_list) do"
    terminal = "\n\t    end\n    end\nend"
    if not source.rstrip().endswith(terminal):
        message = "Verify the stock PopulateOcean exit"
        raise ValueError(message)
    for anchor, before in [(start, BEGIN + (INPUT if grids else "")), (end, END)]:
        source = replace_once(
            source,
            anchor,
            before + anchor,
            message=f"Verify the stock ocean observation point at {anchor!r}",
        )
    # The next draw is sampled once, after the complete natural ocean population.
    last = 'print("OCEAN_POP_END", string.format("%.0f", math.random()*4294967295))'
    return source.rstrip().removesuffix("end") + last + "\nend\n"


def summary(log: Path) -> dict[str, str | int | list[int]]:
    counts: list[int] = []
    digest = hashlib.sha256()
    for raw in tagged_lines(log, "]: OCEAN_POP_"):
        kind, *fields = raw.rstrip().split("\t")
        if kind == "ROOM":
            counts.append(0)
            digest.update(f"ROOM\t{fields[0]}\n".encode())
        elif kind == "ENTITY":
            counts[-1] += 1
            digest.update((raw.rstrip() + "\n").encode())
        elif kind == "END":
            return {
                "entities_per_room": counts,
                "sha256": digest.hexdigest(),
                "next_word": int(fields[0]),
            }
    message = "No completed ocean population was observed"
    raise ValueError(message)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("patch", "summary"))
    parser.add_argument("source", type=Path)
    parser.add_argument("--grids", action="store_true")
    args = parser.parse_args()
    if args.action == "summary":
        sys.stdout.write(json.dumps(summary(args.source)) + "\n")
    else:
        sys.stdout.write(patch(args.source, grids=args.grids))

"""Print scripts/map/ocean_gen.lua with read-only build 763928 fixture observations.

Use the private bundle and seed setup described in the native reference fixture README.
Capture the first OCEAN_ENTER and OCEAN_EXIT grids as row-major, 16-bit grayscale PNGs.
The Rust golden hashes the exit pixels as little-endian u16. OCEAN_RNG prints the
first and last actual outline draws. The first follows the six noise offsets.
"""

import argparse
import sys
from pathlib import Path
from zipfile import ZipFile

OBSERVE = """
local function trace_ocean_grid(name, width, height)
    for y = 0, height - 1 do
        local runs = {}
        local tile, count = world:GetTile(0, y), 1
        for x = 1, width - 1 do
            local next_tile = world:GetTile(x, y)
            if next_tile == tile then
                count = count + 1
            else
                runs[#runs+1] = tile..":"..count
                tile, count = next_tile, 1
            end
        end
        runs[#runs+1] = tile..":"..count
        print(name, y, table.concat(runs, ","))
    end
end
"""

DRAW = """
            ocean_draws = ocean_draws + 1
            if ocean_draws == 1 or ocean_draws == 2*width + 2*height + 4 then
                print("OCEAN_RNG", ocean_draws, string.format("%.0f", r*4294967295))
            end
"""


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path)
    args = parser.parse_args()
    with ZipFile(args.bundle) as archive:
        lua = archive.read("scripts/map/ocean_gen.lua").decode().replace("\r\n", "\n")
    definition = "function Ocean_ConvertImpassibleToWater(width, height, data)"
    entry = "\tdo_squarefill(data.shallowRadius)"
    finish = "\tdo_void_outline()"
    edits = {
        definition: OBSERVE + definition + "\n    local ocean_draws = 0",
        "local r = math.random()": "local r = math.random()" + DRAW,
        entry: f'\ttrace_ocean_grid("OCEAN_ENTER", width, height)\n{entry}',
        finish: f'{finish}\n\ttrace_ocean_grid("OCEAN_EXIT", width, height)',
    }
    for marker, replacement in edits.items():
        if lua.count(marker) != 1:
            parser.error(f"game scripts changed at {marker!r}")
        lua = lua.replace(marker, replacement)
    sys.stdout.write(lua)


if __name__ == "__main__":
    main()

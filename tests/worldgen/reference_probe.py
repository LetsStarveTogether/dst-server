"""Print a copy of the native worldgen entry script for an isolated reference run."""

import argparse
import sys
from pathlib import Path

from probe_common import read_script, replace_once

TASKS = """
    for i, task in ipairs(level.chosen_tasks) do
        local placed = {}
        for j, set in ipairs(task.set_pieces or {}) do placed[j] = set.name end
        local random = table.concat(task.random_set_pieces or {}, ":")
        print("WORLDGEN_TASK", i, task.id, random, table.concat(placed, ":"))
    end
"""
NEXT = """
    print("WORLDGEN_AFTER_SELECTION", string.format("%.17g", math.random()))
"""
MENU = """
    local Customize = require("map/customize")
    local Levels = require("map/levels")
    local json = require("json")
    for location, id in pairs({forest="SURVIVAL_TOGETHER", cave="DST_CAVE"}) do
        local function defaults(category, options)
            local preset = Levels.GetDataForID(category, id)
            for _, option in ipairs(options(location, true)) do
                local key = option.name
                local value = preset.overrides[key]
                if value == nil then
                    value = Customize.GetLocationDefaultForOption(location, key)
                end
                print("WORLDGEN_MENU", location, key, json.encode(value))
            end
        end
        defaults(LEVELCATEGORY.WORLDGEN,
            Customize.GetWorldGenOptionsWithLocationDefaults)
        defaults(LEVELCATEGORY.SETTINGS,
            Customize.GetWorldSettingsOptionsWithLocationDefaults)
    end
    print("WORLDGEN_MENU_END")
"""
RNG = """
    for _, seed in ipairs({0, 1, 42, 12345, 12346, 20261118, 2147483648, 4294967295}) do
        math.randomseed(seed)
        local units, integers = {}, {}
        for i = 1, 6 do units[i] = string.format("%.17g", math.random()) end
        math.randomseed(seed)
        for i = 1, 6 do integers[i] = tostring(math.random(1, 10)) end
        print("WORLDGEN_RNG", seed, table.concat(units, ","),
            table.concat(integers, ","))
    end
"""


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path, help="unmodified game scripts.zip")
    parser.add_argument("seed", type=int)
    parser.add_argument(
        "mode", choices=("seed", "tasks", "after-selection", "rng", "menu")
    )
    args = parser.parse_args()
    if not 0 <= args.seed <= 0xFFFF_FFFF:
        parser.error("seed must fit an unsigned 32-bit integer")
    source = read_script(args.bundle, "scripts/worldgen_main.lua")
    if args.mode != "seed":
        if args.mode == "rng":
            anchor = r'print ("running worldgen_main.lua\n")'
            extra = RNG
        else:
            anchor = "    level:ChooseSetPieces()"
            extra = MENU if args.mode == "menu" else TASKS
            if args.mode == "after-selection":
                extra += NEXT
        try:
            source = replace_once(
                source,
                anchor,
                anchor + "\n" + extra,
                message="game scripts changed; verify the observation point",
            )
        except ValueError as error:
            parser.error(str(error))
    sys.stdout.write(f"SEED = {args.seed}\n" + source)


if __name__ == "__main__":
    main()

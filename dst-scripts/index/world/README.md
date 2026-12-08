# World Generation and Live Shard Simulation

This directory documents **Layer 1D** of the DST Lua architecture: how an isolated `WorldSim` worker generates
deterministic Surface and Cave `savedata` (reimplemented natively in `crates/dst-worldgen`), how 16-bit tiles, Tiled
layouts, scenarios, and retrofits operate, and how live multi-shard worlds run seasons, weather, ocean grids, rifts,
and multiplexed Virtual Rooms.

*(For file-by-file inventories of all 447 `scripts/map/**` and 50 `scripts/scenarios/*.lua` modules, see
[Map and Worldgen Module Map](../modules/map-catalog.md) and
[Support Packages](../modules/support-packages.md#set-piece-scenarios).)*

## Subsystem Pages

| Guide | Core Questions Answered | Primary Source Files |
| --- | --- | --- |
| [Offline World Generation Pipeline](worldgen-pipeline.md) | What is the exact 12-step execution and RNG consumption order from `GEN_PARAMETERS` to chunked `DataDumper` output? When does generation abort and retry (up to 5 tries)? How do `LinkNodesByKeys` and `RestrictNodesByKey` differ? | `worldgen_main.lua`, `prefabswaps.lua`, `map/level.lua`, `map/storygen.lua`, `map/forest_map.lua`, `map/ocean_gen.lua`, `worldentities.lua` |
| [Tile Registries, Static/Maze Layouts, Settings, and Retrofits](tiles-layouts-retrofits.md) | How are 16-bit tile IDs partitioned across land, temporary (`undertile`), ocean, and 9 `*_NOISE` tiles? How do 4-way exit bitmask mazes, `WORLDGEN_GROUP` vs `WORLDSETTINGS_GROUP`, and save retrofits work? | `tilemanager.lua`, `tiledefs.lua`, `tilegroups.lua`, `noisetilefunctions.lua`, `map/object_layout.lua`, `map/maze_layouts.lua`, `worldsettings_overrides.lua`, `map/retrofit_savedata.lua` |
| [Live World State, Caves, Ocean, Rifts, and Virtual Rooms](live-world-and-caves.md) | How are components split across `TheWorld`, `TheWorld.net`, and `TheWorld.shard` on Forest vs Cave? How do Lunar Hail, Acid Rain, dock root-BFS collapse, `resetruins`, Rifts, and Vault/Charlie Virtual Rooms work? | `prefabs/world.lua`, `prefabs/forest*.lua`, `prefabs/cave*.lua`, `prefabs/shard_network.lua`, `components/dockmanager.lua`, `components/riftspawner.lua`, `components/virtualroomset.lua` |

## Offline Generation to Live Multi-Shard Lifecycle

```mermaid
flowchart LR
    Preset["Level Preset + Overrides\n(map/levels + customize.lua)"]
    Worker["Worldgen VM (worldgen_main.lua)\nStory Graph -> WorldSim Voronoi/Tiles\nLayouts -> Ocean/Docks/Archive"]
    Preset --> Worker
    Hydrate["Main VM: PopulateWorld\nWorldSettings_Overrides.Pre/Post\nDoRetrofitting (legacy saves)"]
    Worker -->|"savedata (map + ents + meta)"| Hydrate
    Hydrate --> Forest["Master Shard (Forest)\nTheWorld + forest_network + shard_network"]
    Cave["Secondary Shard (Cave)\nTheWorld + cave_network + shard_network\n(Virtual Rooms: Vault & Charlie Arena)"]
    Hydrate --> Cave
    Forest <-->|"SHARD_RPC & ShardNetwork\n(clock / seasons / sinkholes / portals)"| Cave
```

## Quick Verification Commands (`dst-scripts/`)

```sh
# Trace the 12-stage worldgen entry and retry loop
rg -n "SelectPrefabSwaps|ChooseTasks|AddSetPeices|ChooseSetPieces|forest_map\.Generate|AddWorldEntities" \
  scripts/worldgen_main.lua

# Compare Forest vs Cave world and network entity assembly
rg -n "AddComponent\(" scripts/prefabs/world.lua scripts/prefabs/forest.lua scripts/prefabs/cave.lua \
  scripts/prefabs/world_network.lua scripts/prefabs/forest_network.lua scripts/prefabs/cave_network.lua
```

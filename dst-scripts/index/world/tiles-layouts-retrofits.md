# Tile Registries, Static/Maze Layouts, Settings, and Retrofits

This guide covers the static data structures and upgrade passes shared between offline world generation
(`worldgen_main.lua`) and live server hydration (`PopulateWorld`).

## 16-Bit Tile ID Partition and Noise Resolvers

`scripts/tilemanager.lua` divides 16-bit tile IDs into four disjoint ranges (>=256 slots each, leaving upper dynamic
slots for `AddTile` mods), while `scripts/tiledefs.lua` declares tiles in **render-layer priority order**.

| Tile Group (`tilegroups.lua`) | Representative `WORLD_TILES` | Runtime Backing & Special Rules |
| --- | --- | --- |
| **`LandTiles`** (~60 tiles) | `GRASS`, `FOREST`, `SAVANNA`, `ROCKY`, `MARSH`, `CAVE`, `FUNGUS*`, `SINKHOLE`, `UNDERROCK`, `MUD`, `BRICK*`, `TILES*`, `TRIM*`, `METEOR`, `PEBBLEBEACH`, `ARCHIVE`, `VAULT`, `VENT`, `RIFT_MOON` | Permanent walkable terrain registered into C++ `MapLayerManager` with turf drops (`worldtiledefs.lua`) and footstep sound banks. |
| **`TemporaryTiles`** (4 tiles) | `FARMING_SOIL`, `MONKEY_DOCK`, `OCEAN_ICE`, `CHARLIE_VINE` | Overlay tiles whose original underlying ground/water tile is stored in **`TheWorld.components.undertile`** (`DataGrid`) and restored when tilled soil collapses, docks break, or ice melts. |
| **`OceanTiles`** (7 tiles) | `OCEAN_COASTAL_SHORE`, `OCEAN_COASTAL`, `OCEAN_SWELL`, `OCEAN_ROUGH`, `OCEAN_HAZARDOUS`, `OCEAN_BRINEPOOL`, `OCEAN_WATERLOG` | Water passability, boat drag/anchor depth tiers, wave budgets (`wavemanager`), and drowning checks (`ocean_util.lua`). |
| **`NoiseTiles`** (9 virtual IDs) | `GROUND_NOISE`, `DIRT_NOISE`, `FORESTA_NOISE` / `CAVE_NOISE`, `FUNGUS_NOISE`, `FUNGUSMOON_NOISE`, `ABYSS_NOISE`, `METEOR_NOISE`, `METEORMINE_NOISE`, `VENT_NOISE` | Worldgen-only IDs resolved to concrete tiles during `ConvertToTileMap` via `scripts/noisetilefunctions.lua` (`WorldSim:SetResolveNoiseFunction`; unmapped noise falls back to `DIRT`). |
| **`ImpassableTiles`** | `IMPASSABLE`, `INVALID` | Void / cave abyss border (`drownable` triggers `abyss_fall` over cave void). |

## Static Layouts and 4-Way Bitmask Mazes (`scripts/map/*layout*.lua`)

```mermaid
flowchart LR
    Tiled["Tiled Export (.lua)\n343 files in map/static_layouts/\nBG_TILES (64px) + FG_OBJECTS"]
    Parse["static_layout.lua\nStaticLayout.Get(path, props)"]
    Tiled --> Parse
    Proc["Procedural Specs\nGRID / CIRCLE_EDGE / CIRCLE_RANDOM\nPOSITIONED / RECTANGLE_EDGE"]
    Dict["layouts.lua (~260 named Layouts)\nmaze_layouts.lua (N/E/S/W bitmasks)"]
    Proc --> Dict
    Parse --> Dict
    Stamp["object_layout.lua: Convert / Place\nReserveSpace -> rotate/flip -> emit savedata.ents"]
    Dict --> Stamp
```

- **Maze Bitmask Rooms (`map/static_layouts/rooms/`)**: `maze_layouts.lua` indexes **100** Tiled room variants
  across **24** subdirectories (18 **Ancient Archive**, 17 **Atrium**, and 65 **Ruins** `one`
  /`two`/`three`/`four`/`long` exit shapes) so `forest_map.lua` stamps matching `N/E/S/W` doorway topologies
  cleanly.
- **Runtime Void Stamping (`scripts/maputil.lua`)**: `StaticLayoutPlacer.ScanForStaticLayoutPosition_Spiral` stamps
  layouts (`vault_lobby.lua`, `vault_vault.lua`) into `IMPASSABLE` Cave void **at runtime** while filtering out
  Virtual Room bounding-box collisions (`CreateVRSPositionFilter`).

## WorldGen Vs WorldSettings Overrides and Save Retrofits

`scripts/map/customize.lua` splits customization options into two distinct lifecycles:

| Group | Applied When | Implementation Path |
| --- | --- | --- |
| **`WORLDGEN_GROUP`** | Once during `worldgen_main.lua` | Drives `Level` tasks, `AddSetPeices`, `storygen` branching/loops/islands, `WorldSim` size/roads, and `forest_map` density multipliers (`0..6`, ocean `0..4`). |
| **`WORLDSETTINGS_GROUP`** | Every server boot in `PopulateWorld` (`gamelogic.lua`) | Handled by `scripts/worldsettings_overrides.lua`: **`Pre`** mutates `TUNING.*` *before* `SpawnPrefab(world)`; **`Post`** fires `ms_*` events and configures spawners/weather/rifts *after* `TheWorld` exists. `worldsettingsutil.lua` binds `childspawner`/`spawner`/`pickable` timers to `worldsettingstimer` so mid-campaign slider edits rescale active countdowns cleanly. |

- **Pre-Spawn Save Retrofitting (`savefileupgrades.lua` -> `map/retrofit_savedata.lua`)**: When an older world
  loads, `UpgradeSaveFile` (`VERSION = 5.27`) sets `retrofit_*` flags in `savedata.map.persistdata`. During
  `PopulateWorld` (before entity hydration), `DoRetrofitting` invokes `ocean_retrofit_island.lua` (carving Moon
  Island, Hermit Island, Monkey Island, Waterlogged, Crab King, Whirlpool into existing Forest oceans) and
  `caves_retrofit_land.lua` (stitching Ancient Archive, Lunar Grotto, and Fumarole land chunks into existing Cave
  maps).

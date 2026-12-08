# Map and Worldgen Module Map

`scripts/map/` contains **447 `.lua` files** (~140k lines) that drive both the isolated `worldgen_main.lua` map
generator (mirrored in Rust by `crates/dst-worldgen`) and live-world map retrofitting
(`scripts/map/retrofit_savedata.lua`). An additional **18 root bridge files** (`worldgen_main.lua`, `tiledefs.lua`,
`tilemanager.lua`, `worldsettings_overrides.lua`, etc.) are cataloged in
[Root Scripts](root-scripts.md#7-worldgen-entry-tiles-ocean-and-settings-18-files).

## Directory Breakdown (`scripts/map/` -- 447 Files)

| Path | Files | Role & Contents |
| --- | ---: | --- |
| `scripts/map/*.lua` | 44 | Core story/graph builders, `forest_map.Generate`, layout stampers, ocean/dock/archive passes, retrofits, customization schema. |
| `scripts/map/levels/*.lua` | 4 | Level & playstyle presets: `forest.lua`, `caves.lua` (`DST_CAVE`, `DST_CAVE_PLUS`), `lavaarena.lua`, `quagmire.lua`. |
| `scripts/map/tasksets/*.lua` | 4 | Task pool selectors: `forest.lua` (`default`, `classic`), `caves.lua` (`cave_default`), `lavaarena.lua`, `quagmire.lua`. |
| `scripts/map/tasks/*.lua` | 10 | Task definitions: `dst_tasks_forestworld` (26, incl. 5 MoonIsland `island1`), `forest` (47), `caves` (39), `ruins` (15), `island_hopping` (6), `maxwell` (4), `DLCtasks` (1), `lavaarena` (1), `quagmire` (1), `moonisland_tasks` (redirect). |
| `scripts/map/rooms/forest/*.lua` | 25 | **138 surface rooms**: biome terrain, `starts`, `blockers` (36), `giants`, `pigs`, `merms`, `beefalo`, `bee`, `spider`, `chess`, `walrus`, `wormhole`, `terrain_moonisland` (8), `terrain_ocean` (6 ocean fake rooms), `DLCrooms` (17). |
| `scripts/map/rooms/cave/*.lua` | 16 | **115 cave rooms**: `ruins` (29), `bluemush` (8, incl. Lunar Grotto), `greenmush`, `redmush`, `fungusnoise`, `bats`, `rabbits`, `rocky`, `mud`, `sinkhole`, `spillagmites`, `swamp`, `terrain_mazes` (3), `toadstoolarena`, `vents` (7). |
| `scripts/map/rooms/test.lua` | 1 | 9 test/Maxwell rooms (`Exit` and `Blank` live in `map/rooms.lua`). |
| `scripts/map/static_layouts/*.lua` | 240 | Root Tiled `.lua` exports: player starts, Charlie stages, sculptures/chess, 27 `skeleton_*` boons/POIs, blockers, ruins altars/barracks, ocean setpieces (`crabking`, `hermitcrabisland`, `monkeyisland_*`, `brinepool*`, `waterlogged*`), rifts/vault (`vault_lobby`, `vault_vault`, `junk_yard1`, `balatro`, `batbosscave1..3`). |
| `scripts/map/static_layouts/events/*.lua` | 2 | Event arenas: `lava_arena.lua`, `quagmire_kitchen.lua`. |
| `scripts/map/static_layouts/grotto/*.lua` | 1 | Lunar Grotto centerpiece (`grotto_start.lua`). |
| `scripts/map/static_layouts/rooms/*/*.lua` | 100 | **24 maze-piece subdirectories** stamped by 4-way exit bitmasks (`N/E/S/W`): **Archive** (6 dirs, 18 files), **Atrium** (5 dirs, 17 files), and **Ruins Mazes** (13 dirs x 5 variants `one..four,long` = 65 files). |

## Complete File-by-File Table of Core `scripts/map/*.lua` (All 44 Files)

| Group | File | Primary Exports / Role |
| --- | --- | --- |
| **Pipeline & Story Graph (6)** | `forest_map.lua` | `Generate`, `MULTIPLY`, `CLUMP`: orchestrates `BuildStory`, `WorldSim` Voronoi/tilemap/roads, layouts, ocean, docks, bunches, archive, and required-prefab validation. |
| **Pipeline & Story Graph** | `storygen.lua` | `Story`, `BuildStory`: partitions regions, expands tasks into room graphs, links via lock-and-key, adds BG/Blocker/Cove subnodes. |
| **Pipeline & Story Graph** | `network.lua` | `Graph`: hierarchical task subgraphs, `WorldSim:AddChild` site creation, `LockGraph`, `SaveEncode`. |
| **Pipeline & Story Graph** | `graphnode.lua` | `Node`: Voronoi room representation (`ConvertGround`, `PopulateVoronoi`, `PopulateExtra`, `PopulateChildren`). |
| **Pipeline & Story Graph** | `graphedge.lua` | `Edge`: intra/inter-task graph edges, lock metadata, and color encoding. |
| **Pipeline & Story Graph** | `stack.lua` | Minimal LIFO stack helper for story traversal. |
| **Levels, Tasks & Rooms (15)** | `level.lua` | `Level`, `LEVELTYPE`, `PLAYSTYLE_DEFS`: `ChooseTasks`, `ChooseSetPieces`, task substitution. |
| **Levels, Tasks & Rooms** | `levels.lua` | Preset registry (`GetLevelList`, `GetDataForLevelID`, mod level merging). |
| **Levels, Tasks & Rooms** | `locations.lua` | Registers `"forest"`, `"cave"`, `"lavaarena"`, `"quagmire"` location schemas. |
| **Levels, Tasks & Rooms** | `settings.lua` | Legacy settings preset loader (`SETTINGS_PRESETS`). |
| **Levels, Tasks & Rooms** | `startlocations.lua` | Spawn presets (`DefaultStart`, `PlusStart`, `DarknessStart`, `CaveStart`, event starts). |
| **Levels, Tasks & Rooms** | `task.lua` | `Task` class (`locks`, `keys_given`, `room_choices`, `entrance_room`, `background_room`, `region_id`). |
| **Levels, Tasks & Rooms** | `tasks.lua` | Loads all 10 `map/tasks/*.lua` files and exposes `GetTaskByName`. |
| **Levels, Tasks & Rooms** | `tasksets.lua` | Loads all 4 `map/tasksets/*.lua` files and exposes `GetGenTasks`. |
| **Levels, Tasks & Rooms** | `rooms.lua` | Loads all 42 `map/rooms/**/*.lua` files, defines `"Exit"` & `"Blank"`, exposes `GetRoomByName`. |
| **Levels, Tasks & Rooms** | `room_functions.lua` | `RUNCA` (`WorldSim:RunCA` cellular automata tile pass) and `PlaceLightBeam`. |
| **Levels, Tasks & Rooms** | `lockandkey.lua` | 44 `KEYS`, 37 `LOCKS`, and the `LOCKS_KEYS` unlock matrix. |
| **Levels, Tasks & Rooms** | `blockersets.lua` | Named blocker room pools (`all_walls`, `all_chess`, `all_trees`, `all_ice`, `all_hounds`, `insanity`). |
| **Levels, Tasks & Rooms** | `maptags.lua` | `MakeTags()`: room/node tags (`Maze`, `Labyrinth`, `Town`, `Nightmare`, `Atrium`, `lunacyarea`, `RoadPoison`, `ForceDisconnected`, spawner tags). |
| **Levels, Tasks & Rooms** | `terrain.lua` | `TERRAIN_FILTER`: per-prefab disallowed ground tile lists filtering `PopulateVoronoi`. |
| **Levels, Tasks & Rooms** | `resource_substitution.lua` | Biome rock/tree/flower/berry/carrot substitution tables applied per task. |
| **Layouts, Bunches & Setpieces (12)** | `layout.lua` | `Layout` base descriptor (`STATIC`, `GRID`, `CIRCLE_EDGE`, `CIRCLE_RANDOM`, `POSITIONED`, `RECTANGLE_EDGE`). |
| **Layouts, Bunches & Setpieces** | `static_layout.lua` | `StaticLayout.Get`: parses Tiled `.lua` layers (`BG_TILES` 64px grid + `FG_OBJECTS` with `scenario`/`data.*`). |
| **Layouts, Bunches & Setpieces** | `layouts.lua` | Master `Layouts` dictionary (~260 logical setpieces mapped to `StaticLayout` or procedural `Layout`). |
| **Layouts, Bunches & Setpieces** | `maze_layouts.lua` | Builds 4-way exit bitmask (`N/E/S/W`) room variants for Ruins, Atrium, and Archive mazes. |
| **Layouts, Bunches & Setpieces** | `object_layout.lua` | `Convert` & `Place`: reserves `WorldSim` space, rotates/flips tiles & objects, emits entity records. |
| **Layouts, Bunches & Setpieces** | `placement.lua` | Geometric point generators (`posfnCircEdge`, `posfnCirc`, `posfnGrid`, `posfnRectEdge`). |
| **Layouts, Bunches & Setpieces** | `extents.lua` | Bounding box and radius calculator for layout footprints. |
| **Layouts, Bunches & Setpieces** | `bunches.lua` | Cluster definitions (`seastack_spawner_*`, `saltstack_*`, `wobster_*`, `waterplant_*`, Archive `rubble1`/`2`). |
| **Layouts, Bunches & Setpieces** | `bunch_spawner.lua` | Worldgen cluster expander (`BunchSpawnerInit`, `BunchSpawnerRun`). |
| **Layouts, Bunches & Setpieces** | `boons.lua` | 24 `skeleton_*` camp/corpse layouts grouped by `Any` and `Rare` (98% reroll rejection). |
| **Layouts, Bunches & Setpieces** | `traps.lua` | Worldgen trap setpiece table (`DevGraveyard`, `SleepingSpider`, `ChilledBase`, `HotBase`, `InsaneBase`, etc.). |
| **Layouts, Bunches & Setpieces** | `pointsofinterest.lua` | POI setpiece table (`skeleton_construction`, `skeleton_gravedigger`, `skeleton_hunter*`, etc.). |
| **Layouts, Bunches & Setpieces** | `protected_resources.lua` | Guarded resource setpieces (`leif_forest`, `spider_forest`, `tallbird_rocks`, `wasphive_grass_easy`, `hound_rocks`). |
| **Ocean, Special Passes & Config (6)** | `ocean_gen.lua` | `Ocean_PlaceSetPieces`, `Ocean_ConvertImpassibleToWater` (Gaussian-blended depth noise + shoreline), `PopulateOcean`. |
| **Ocean, Special Passes & Config** | `ocean_gen_config.lua` | Octave noise constants, depth thresholds, and ocean setpiece budgets. |
| **Ocean, Special Passes & Config** | `waterlog_worldgen.lua` | Waterlogged giant-tree biome helpers. |
| **Ocean, Special Passes & Config** | `monkeyisland_worldgen.lua` | `MonkeyIsland_GenerateDocks`: recursive `MONKEY_DOCK` pier growth, posts, huts, and endpoint cannons. |
| **Ocean, Special Passes & Config** | `archive_worldgen.lua` | `AncientArchivePass`: assigns cyclic `product_orchestrina` blueprints across 3 Archive founts. |
| **Ocean, Special Passes & Config** | `customize.lua` | Complete option schema for `WORLDGEN_GROUP` and `WORLDSETTINGS_GROUP` spinners, defaults, and shard filters. |
| **Aliases & Save Retrofits (4)** | `customise.lua` | 1-line legacy alias returning `require("map/customize")`. |
| **Aliases & Save Retrofits** | `retrofit_savedata.lua` | `DoRetrofitting(savedata, world_map)`: pre-spawn save-data tile/topology upgrade orchestrator. |
| **Aliases & Save Retrofits** | `caves_retrofit_land.lua` | Stitches Archive, Lunar Grotto, and Fumarole chunks into existing Cave `savedata`. |
| **Aliases & Save Retrofits** | `ocean_retrofit_island.lua` | Stamps Moon Island, Hermit Island, Monkey Island, Waterlogged, Crab King, and Whirlpool into older oceans. |

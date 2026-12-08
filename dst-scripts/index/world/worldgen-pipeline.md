# Offline World Generation Pipeline

World generation runs inside an isolated Lua 5.1 worker VM (`scripts/worldgen_main.lua`, `WORLDGEN_MAIN = 1`) backed
by C++ `WorldSim` and mirrored bit-for-bit in Rust by `crates/dst-worldgen`. The script ends with
`return LoadParametersAndGenerate(false)`, decoding `GEN_PARAMETERS` and `GEN_MODDATA` and returning per-section
`DataDumper` strings.

![12-Stage World Generation and savedata Pipeline](../assets/worldgen-pipeline.svg)

## Exact 12-Stage Generation Order (`worldgen_main.lua` -> `forest_map.lua`)

| Stage | Entry (`scripts/...`) | Exact Operations & Retry Conditions |
| ---: | --- | --- |
| **1. Level Init** | `worldgen_main.lua:378` | Seeds `math.randomseed(SEED)` before and after `ModManager:LoadMods(true)` (`modworldgenmain.lua`), constructs `Level(world_gen_data.level_data)`, asserts `prefab = level.location` (`"forest"` / `"cave"`). |
| **2. Prefab Swaps** | `prefabswaps.lua` (`line 394`) | **Runs before `ChooseTasks`**: selects active starting resource variants (`grass` vs `grassgekko`, `sapling` vs `twiggytree`, regular vs juicy berries) by `prefabswaps_start` (`classic`, `default` 3:1, `highly random`). |
| **3. Choose Tasks** | `map/level.lua:124` | Loads taskset (`tasksets.GetGenTasks`), runs `TaskSetPreInit` & `LevelPreInit`, copies mandatory `tasks`, shuffles & picks `numoptionaltasks` from `optionaltasks`, applies `resource_substitution`. |
| **4. Inject Setpieces** | `worldgen_main.lua:249` (`AddSetPeices`) | Appends 1 trap, 1 POI, 1 protected resource, `touchstone`-scaled `ResurrectionStone`s, and `3..8 * mult` boons (`"Rare"` boons face 98% reroll rejection) into `level.set_pieces`. |
| **5. Distribute Setpieces** | `map/level.lua:167` (`ChooseSetPieces`) | Assigns `required_setpieces`, `random_set_pieces`, and `level.set_pieces` across `chosen_tasks` (max 1 named setpiece per task; skips tasks with `level_set_piece_blocker = true` such as MoonIsland). |
| **6. Retry Envelope** | `worldgen_main.lua:407` | Attempts `forest_map.Generate(...)`**up to 5 times** (`try = 1..5`). On `nil` return, runs `collectgarbage("collect")` + `WorldSim:ResetAll()` before retrying; returns `nil` after 5 failures. |
| **7. Story Topology** | `map/storygen.lua` (`BuildStory`) | Splits tasks by `region_id` (`mainland`, `island1` MoonIsland, `ruins_island`). Builds task `Graph`s, links via **Lock-and-Key**, attaches `"START"` node, `BG_` subnodes (`0..2` surface, `0..1` cave), two `BLOCKER_BLANK` pinch nodes per entrance room, coastal `AddCoveNodes` (35%), and ocean fake rooms. |
| **8. `WorldSim` Bake** | `map/forest_map.lua:487` | `WorldGen_VoronoiPass(100)` -> places secondary regions (`AddRegionsToMainland`, 2x4 `REGION_LINK_SUB` chains + `VoronoiPass(50)`) -> `WorldGen_Commit()` -> `ApplyPoisonTag` -> `ConvertToTileMap(min_size)` -> `SeparateIslands` -> `ForceConnectivity` -> `DrawRoads` (surface only) -> `RUNCA` -> `SaveEncode` -> **aborts if any site area `< 8` tiles**. |
| **9. Layouts & Voronoi** | `map/forest_map.lua:634` | Carves `"Labyrinth"` (`RunMaze`) & `"Maze"` (4-way bitmask Tiled pieces for Ruins/Atrium/Archive) -> stamps static layouts (`ConvertGround`) -> **`DetectDisconnect()` (>5% disconnected aborts)** -> `PopulateVoronoi` (`countprefabs`, `distributeprefabs` filtered by `TERRAIN_FILTER`, saves `generated.densities` at `1/10000` precision). |
| **10. Ocean & Post-Passes** | `ocean_gen.lua`, `monkeyisland_worldgen.lua`, `archive_worldgen.lua` | Places offshore setpieces -> converts impassable to Gaussian-blended depth noise (`OCEAN_COASTAL`/`SWELL`/`ROUGH`/`HAZARDOUS` + shoreline + void border) -> `PopulateOcean` -> grows recursive `MONKEY_DOCK` piers -> pairs reciprocal wormholes (`2300000+`) -> expands `bunch_spawner` clusters -> `AncientArchivePass` -> **verifies `required_prefabs` & start portal (retries if short)**. |
| **11. Map Encoding** | `map/forest_map.lua:929` | `WorldSim:GetEncodedMap` outputs `tiles`, `tiledata`, `nav`, `adj`, `nodeidtilemap`; records `world_tile_map`, `roads`, initial `world_network.persistdata`, and `savedata.meta` (`seed`, `level_id`, `session_identifier`, `saveversion`). |
| **12. Validation & Dump** | `worldgen_main.lua:455` | `CheckMapSaveData` validates required fields; `worldentities.AddWorldEntities` injects `POCKETDIMENSIONCONTAINER_DEFS` at `(0, 0)`; `DataDumper` serializes `map`/`meta`/`mods`/`world_network` and **each `data.ents[prefab]` array separately**. |

## Lock-and-Key Linking Modes (`scripts/map/storygen.lua`, `lockandkey.lua`)

`storygen.lua` connects task subgraphs using two distinct key-evaluation rules over 37 `LOCKS` and 44 `KEYS`:

| Mode | Used By | Unlock Rule & `branching` Parameter |
| --- | --- | --- |
| **`LinkNodesByKeys`** | Surface `forest` mainland | **Cumulative keyring**: `availableKeys` accumulates `keys_given` from **all** tasks placed so far; unlocks a candidate when every lock in `task.locks` is satisfied. Parent depth follows `branching` (`most` = min `story_depth`, `least` = max `story_depth`, `never` = last placed node, `default` = random). |
| **`RestrictNodesByKey`** | `cave`, `lavaarena`, `quagmire`, secondary islands | **Single-parent match**: a single already-placed parent task's `keys_given` must satisfy **all** locks of the candidate task. |

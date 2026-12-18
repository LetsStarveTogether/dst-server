# Native World Generation Reference

The fixtures record observed outputs from unmodded Linux dedicated servers.
Keep the build number with each measurement because seasonal events can change generation for the same seed.

## Build 768513

The Linux dedicated server reported `768513` in `version.txt` and the script checkout was `ea08010c`.
The active event is Winter's Feast.
The stock opening season is still autumn.
The default menu adds five settings to forests and eight to caves.
The terrain filter allows red, green and blue mushrooms on marsh tiles.

`native-768513.json` includes fresh forest population and density measurements for seeds 12346, 81731, 20261118 and 240731.
It also records the combined entity groups after dock placement for seeds 12346 and 580927.
Ground layouts, ocean-only population data and other unchanged measurements come from build 765779.
For cave seeds 12346 and 318735 the maze, custom tiles and layouts still match the previous measurements.
`cave.json` records the new ordinary room population for both seeds.
`opening-state.json` uses metadata from the new forest save for seed 694927.
The season and injected world entity samples are unchanged.

`menu-768513.json` records the extra defaults written by the world creation menu.
Use the private script procedure below with `reference_probe.py` in `menu` mode.
Each `WORLDGEN_MENU` line reports the location, key and JSON value for a stock master shard.
Remove only the keys already in the stock level's overrides.
Use a fresh unmodified bundle for actual world comparisons.
With only `leveldataoverride.lua`, the full menu samples contained 201 forest overrides.
The master cave had 138 overrides and the secondary cave had 134.
The secondary cave inherits the master's shared settings and omits the four seasonal lengths.
`CaveOptions::default()` describes the secondary cave.
For a cave that is its own master, use `CaveOptions::from_overrides(&default_cave_overrides(true))?`.

The forest population probes use explicitly small, roadless forests.
Previews and complete worlds use the client menu defaults.
The forest has roads and both shards have a minimum side of 425 tiles.

Full-world inputs are in [native_cases.json](../../../../tests/worldgen/native_cases.json).
Run [native_acceptance.py](../../../../tests/rust/native_acceptance.py) against a matching dedicated server build.
Each case runs both generators with the same shard role, preset, settings and seed.
Compare the first successful attempt, the complete `at_generation` records and companion `.meta` tables.
`compare_generated` preserves entity indices, typed keys and references.
It ignores independent session identifiers only if no other key or value refers to either identifier.
A missing or mismatched build leaves the result unverified.
For exhaustion cases, verify the native rejection and retry counters.
A timeout alone does not prove exhaustion.

Forest seed 2170552653 and cave seed 1526541233 cover a site and a circle that share a sweep coordinate.
Their starting edges are two and four steps around the polygon from the site edge.
For cave seed 3552611852 the circle is lower, so the site edge still comes last in the sweep.
Forest seed 2945726449 covers a site that triggers another circle immediately on the second generation attempt.
Cave seed 12346 starts in winter with classic resources on attempt one and highly random resources on attempt two.
Seeds 76737 and 76739 cover random starting seasons in medium and huge caves.
In a separate 30-case cave check, both engines exhausted five attempts on seed 76736.
For the other 29 cases we compared the original save files from both engines in Lua 5.1.
The check included all four encoded grids and the companion `.meta` tables.
Each session ID matched its directory and occurred only once in the world file.
Excluding that ID, all keys and values matched, including indices within each prefab.
The order in which `pairs` visited different prefabs varied between saves.
Changing the starting edge can also renumber saved adjacency rows even when tiles and entities are identical.

## Build 765779

The Linux x86-64 reference used `quay.io/wh2099/dst-server@sha256:aed7154f8cbba22a0ebda4d6baaa1fe9e15efa276cb50ce7ec4377307e18f09c`.
The installation reported `765779` in `version.txt` and the script checkout was `7694d415`.
Hallowed Nights is inactive by default.
The starting flower, room contents and four resource boons all affect subsequent random draws.
The cave generator shares those boon definitions.

Earlier checks of build 765779 covered 2,247 inputs, including 1,345 successful forests and 800 successful caves.
Both engines exhausted the first five attempts on the other 102 inputs, as confirmed by native retry counters.
These inputs include targeted cases and do not estimate the failure rate for arbitrary seeds.
A separate Lua 5.1 check covered at least one successful save for each of 240 forest and 120 cave configurations.
It crossed five size values, eight starting season settings and three starting resource settings.
We tested both `default` and `large` explicitly, and both road settings for forests.
The two samples overlap.

The separate `after-selection` probe below consumes an extra draw and cannot supply a complete world for comparison.
Seeds 881267289 and 2626277707 (classic resources) each saved on attempt two.
The first skips a missing random layout, while the second shuffles a task past the end of the optional list.
Seeds 915524210 and 1008287247 exercise the first and second area draws in `GetRandomFromLayouts`.
The original server instead raises a Lua error when selecting a destination task for seeds 972084948 and 547664888.
Seed 3898711524 reaches `FindMainlandNodesForNewRegion`.
The comparator in `storygen.lua:754` receives a nil bucket.
These cases distinguish a missing entry that Lua skips from a missing entry that it dereferences.

`cave.json` retains the earlier story and terrain observations.
The maze, custom tiles, ground layouts and population for 12346 and 318735 were rechecked on 765779.
The unchanged early generation stages still use `native-763928.json`.

## Build 763928

The following historical measurements describe build 763928 unless otherwise indicated.

A separate replay checked 256 inputs on 763928, with 171 forests and 85 caves.
The pre-update generator disagreed on 18 forests and 7 caves.
With the old event data, the corrected generator matched all 247 successful saves and their attempt numbers.
Both implementations exhausted five attempts on the other nine inputs.
The sample includes targeted edge cases, so the counts do not estimate a failure rate for arbitrary seeds.

`native-763928.json` records observations from Klei's Linux x86-64 dedicated server.
The image was `quay.io/wh2099/dst-server@sha256:f1bbe8304b2b6ba070b99d06273b0a0a2d3cecb381de410dcbb24e4eaa887158`.
Its `/install/version.txt` reads `763928`.

Prepare an empty offline room with `tests/rust/prepare_probe.py`.
Use one unmodded shard with the listed presets and overrides.
Cases starting with `s` use a forest shard and cases starting with `c` use a cave shard.
Set `bundle` to the original game's `scripts.zip`.
From the SDK checkout, create a private copy and preserve both stock calls to `SetWorldGenSeed`.

```sh
scratch=$(mktemp -d)
mkdir -p "$scratch/scripts"
cp "$bundle" "$scratch/scripts.zip"
python3 tests/worldgen/reference_probe.py "$bundle" 81731 after-selection > "$scratch/scripts/worldgen_main.lua"
(cd "$scratch" && 7z u -tzip scripts.zip scripts/worldgen_main.lua >/dev/null)
```

Mount the copy at `/install/data/databundles/scripts.zip` in the disposable test server.
Choose `tasks` to record task selection, `rng` to sample the VM, or `seed` to repeat the full world independently.
The `after-selection` mode consumes one extra draw. Stop that run at `WORLDGEN_AFTER_SELECTION`.

- `rng` records the first six unit draws and the first six draws in [1, 10], after separately seeding each sequence.
  The probe prints unit draws with `%.17g` before the game's ordinary second initialization.
- `prefab_swaps` preserves the order of native `Prefab Swap Selection:` messages.
- `tasks` preserves `ipairs(level.chosen_tasks)` order immediately after `level:ChooseSetPieces()`.
  Each entry records its ID, `random_set_pieces` strings, and `set_pieces[j].name` values in order.
- `attempt` counts the successful attempt plus the native retry messages before it.
- `map` records dimensions and the presence of `adj` and `persistdata` in the first world file before a gameplay save.
  Layer hashes cover the decoded row-major little-endian `u16` grid after its nine-byte `VRSN` header.
  For small roadless forests, seed 12346 succeeded on the first attempt and 947801 on the fourth.
  For seed 816007, the 348 × 348 forest lacked a monkey queen.
  The server retried and saved a 366 × 366 forest.
  Seed 12346 with `season_start="winter"` reproduced the entire native save with snow and 20 days left in winter.
  Build 763928 loaded this Rust-generated playable room's first save on cold start.
  The server reported winter, full snow cover and one multiplayer portal, then shut down normally.
  A separate native run for 81731 with `winter|summer` also chose winter.
  With all four starting seasons enabled, seed 379143 retried after lacking a bishop sculpture once and a monkey queen twice.
  Its fourth attempt started in autumn.
  Seed 580927 exposed a road between rooms on different landmasses.
  After excluding that road, the complete fourth attempt matched the native forest with roads and four starting seasons.
  A fresh prediction for 1530791 combined roads with a choice of winter or summer.
  The native server retried once after missing `charlie_stage_post`, then started a 407 × 407 forest in summer.
- `held_out` records a fourth seed and its next `math.random()` after setpiece selection.
  Three swaps, all 20 tasks and their setpieces, and the next draw matched a previously recorded Rust prediction.
- `selection_settings` repeats that probe for the classic forest and a cave with highly random starting resources.
- `story` contains SHA-256 digests for the mainland and lunar island room graphs.
  These cover ordered nodes, layouts and connections within and between tasks.
  The initial vertex digest records first appearances when reading each native edge's second endpoint, then its first.
  Random draws at these checkpoints come from separate runs.
  For two seeds, native `WorldSim:GetSite` supplied one coordinate pair per node after `WorldGen_VoronoiPass(100)`.
  The second sample followed the lunar island's `WorldGen_AddNewPositions` and `WorldGen_VoronoiPass(50)`.
  The site digests sort IDs and hash a UTF-8 line per site, using tab-separated ID, x bits and y bits, then LF.
  Each coordinate is an IEEE 754 binary32 value written as eight lowercase hexadecimal digits.
- `terrain` hashes the initial terrain after conversion, island separation and forced connectivity, before population.
  For each stage, hash rows from top to bottom, columns from left to right, as contiguous little-endian `u16` values.
  Site coordinates use the same format as `story`.
  Polygon lines sort on node ID and append a tab and comma-separated x/y bit patterns for each vertex, followed by LF.
  Flag lines contain the sorted node ID, decimal site flags, and whether `ClearNodeLinks` ran (0 or 1), separated by tabs.
  `force_next_unit` is the first Lua random draw after forced connectivity in a separate run.
  `topology_nodes_sha256` preserves native SaveEncode order before the later static island layouts.
  Hash each row as tab-separated ID, kind, area, x, y, cx, cy and LF, with cx and cy formatted to two decimal places.
  `saved_topology_sha256` covers the entire topology returned by `SaveEncode`, before the node ID grid is built.
  Nonempty tables with keys 1 through n become arrays. Empty tables and other tables become objects.
  Hash compact JSON with sorted object keys, integers without decimal places, and no trailing newline.
  The polygon digest for seed 12346 reads 272 story rooms from its initial native save.
  Each row contains the room ID, a tab, each saved `x,y;` vertex in order, and LF.
  The three island layouts appended later are outside this stage.
  The initial node ID grid comes from the fifth `GetEncodedMap` result just after `CreateNodeIdTileMap`.
  Each tiledata digest uses the second result in a separate run stopped at that stage, since encoding changes tiles.
  Both encoded grids omit the nine-byte `VRSN` header when hashing.
- `terrain_held_out` records those three tile grids for seed 947801 before comparison with the frozen Rust prediction.
  The first native attempt later retried because it could not place the required monkey queen.
- `ground_layouts` records 417 layout attempts across five seeds during native `ConvertGround`.
  `rules_sha256` hashes room ID, NUL, layout name and LF in traversal order, including rules with a count of zero.
  Layout rows contain `L`, room, layout and the integer `x,y` origin (or `-` when placement failed).
  Each entity appended to native save data contributes an `E` row with prefab, x, z and remaining saved properties.
  Encode x and z as 16 lowercase hexadecimal digits of their binary64 bits and properties as compact sorted-key JSON.
  Separate fields with tabs and end each UTF-8 row with LF.
  `first_sha256` covers the first layout with its entities and `all_sha256` covers all attempts in native order.
  Tile and tiledata digests cover the complete grids after `ConvertGround`.
  `nodeid_sha256` and the first native random `next_word` are included where sampled.
  On seed 240731, direct `GetTile` reads captured the terrain before `GetEncodedMap` removed isolated tiles.
  The initial Rust prediction differed at cell (127, 62) in terrain and tiledata.
  Applying edge offsets before narrowing coordinates to binary32 reproduced the three earlier stages and both
  complete grids after `ConvertGround`.
  For seed 580927, the frozen prediction matched the native layout and grids on its first independent run.
  Later cleanup changed two terrain cells in that world.

To collect graph digests, choose `seed` mode and put this second script in the same private bundle.

```sh
mkdir -p "$scratch/scripts/map"
python3 tests/worldgen/story_probe.py patch "$bundle" > "$scratch/scripts/map/storygen.lua"
(cd "$scratch" && 7z u -tzip scripts.zip scripts/map/storygen.lua >/dev/null)
python3 tests/worldgen/story_probe.py hash /path/to/completed/shard/server_log.txt
```

Add `--next-draw mainland` or `--next-draw lunar` to `patch` for a separate run, stopping at `WORLDGEN_STORY_RNG`.

For the three terrain grids, use `tests/worldgen/terrain_probe.py patch "$bundle"` to generate
`scripts/map/forest_map.lua` for a private bundle, then pass the resulting log to `terrain_probe.py hash`.
The sampler reads only grid dimensions and individual tiles. The command hashes the first attempt.
Add `--cleanup` to both commands to sample three later stages.
These run after layouts, after isolated tile repairs, and after disconnection cleanup.
The survival forest preserves disconnected areas by default.
To exercise removal, set `keep_disconnected_tiles = false` in the world generation overrides.
Use `GetTile` for these observations.
`GetEncodedMap` can repair isolated tiles, so encoding an intermediate grid affects later observations.

The default cleanup repaired four cells for seed 12346, zero for 81731 and eight for 947801 on its first attempt.
The separate 240731 observation encoded the terrain before cleanup and recorded two repairs in the encoded and final grids.
With disconnected tiles removed, seed 81731 lost 3,085 cells out of 114,244.
Each removed cell gained bit `0x2000` in its packed tile data.
Separate runs read the same next random word at cleanup entry and exit.
It was 4115460776 for default 12346 and 728416089 for 81731 with removal enabled.

The `population` samples cover every ordinary room with candidate points in the first surface attempt.
Run `tests/worldgen/population_probe.py rooms "$bundle"` and `finish "$bundle"` to produce
`scripts/map/graphnode.lua` and `scripts/map/forest_map.lua` for the same private bundle.
Pass the shard log to `population_probe.py summary` to hash room IDs, candidate counts
and the ordered prefab, position and spiderden stage of each entity.
The terminal sample draws one word immediately after all rooms finish.
Use `population_probe.py densities "$bundle"` for a separate run and `density-summary` on its log
to verify the saved per-room resource densities.
The digest sorts room IDs and prefab names and records each density's binary64 bits,
including entries for inactive resource variants.

The `ocean_surface` samples cover the first attempt through `MonkeyIsland_GenerateDocks`.
Use `tests/worldgen/ocean_surface_probe.py patch "$bundle"` for the private `scripts/map/forest_map.lua`,
then run `ocean_surface_probe.py hash server_log.txt`.
The probe reads terrain directly and records each prefab group in original insertion order.
For seeds 12346 and 580927, the digest includes every entity with its full saved properties and binary64 position.
The 81731 observations cover each ocean layout, its five water populations and the docks.
Compare packed tile data, room IDs and the five topology fields present at this stage with the decoded first save.
Native encoding repaired one additional isolated tile in 12346 and 81731.
The 580927 Rust terrain, packed data, room ID grid, entity count and digest, and next random word
were frozen before its first native ocean run.

For `ocean_population`, run `tests/worldgen/ocean_population_probe.py patch "$bundle"`
to produce `scripts/map/ocean_gen.lua`.
The observer follows the five water types in native order,
recording ordinary entities after each type places its layouts.
`ocean_population_probe.py summary server_log.txt` reports counts per water type, a digest of ordered prefab names
and positions, and the first random word after all five finish.

For monkey island docks, use `reference_probe.py` in `seed` mode and add the dock observer to the same private bundle.

```sh
mkdir -p "$scratch/scripts/map"
python3 tests/worldgen/reference_probe.py "$bundle" 81731 seed > "$scratch/scripts/worldgen_main.lua"
python3 tests/worldgen/docks_probe.py patch "$bundle" > "$scratch/scripts/map/monkeyisland_worldgen.lua"
(cd "$scratch" && 7z u -tzip scripts.zip scripts/worldgen_main.lua scripts/map/monkeyisland_worldgen.lua >/dev/null)
python3 tests/worldgen/docks_probe.py hash /path/to/shard/server_log.txt 81731
```

The output contains the three markers, terrain at each first read, and digests for the final grid and ordered prefabs.
Existing random calls identify the stream position.
Unread terrain cells have value 65535 in the sparse grid digest.
The dock generator wrote 108 cells and added 182 entities for seed 12346, and 85 cells and 140 entities for 81731.
To reproduce the packed data for 12346, use two further runs of the same seed.
In `forest_map.lua`, collect the second result of `WorldSim:GetEncodedMap(join_islands)` just before the dock call
in one run and just after it in the other.
Decode its base64, skip the nine-byte header and read little-endian `u16` words.
For `flags` take each written cell's initial word in write order.
For `flags_sha` hash the exit words at those positions, filling the rest of the grid with 65535.
Clearing bit `0x4000` at the 108 written positions accounts for every packed difference.
The encoder repaired one terrain cell outside the docks on exit.

The two first attempts also sampled rocks, markers and their target prefabs before and after `Graph:GlobalPostPopulate`.
Seeds 12346 and 81731 each added eight wormholes, plus 83 and 67 rocks respectively.
Positions, saved properties and order within each prefab matched, and neither run consumed a random draw in this phase.

## Surface Roads

`surface-roads-763928.json` covers 744 routes and 2,218 ordered control points on seven small surfaces with default roads.
Each grid coordinate was read from the game's `GetRoad` directly after `DrawRoads`.
Seeds 580927, 240731 and 42 had their Rust paths frozen before comparison.
The default PigVillage trail to PigKingdom occurs in all three.
Seeds 119 and 93 distinguish the trail with the fewest links from paths measured by geometric distance.
For 12346 the game's later minimum length was 4, leaving 18 saved roads and 124 points.
The saved reference includes the numeric road keys, weights and world coordinates.

Run `tests/worldgen/road_probe.py patch "$bundle"` to prepare the private `scripts/map/forest_map.lua`.
Run `road_probe.py hash server_log.txt` after the sample.
Add `--saved` to both commands for the final successful attempt.
All digests begin with the map side as a little-endian u32.
Each road contributes its key (u32), weight (f64), point count (u32) and coordinate pairs
(f32 for raw tiles, f64 for saved world positions).

Run `tests/worldgen/road_mask_probe.py patch "$bundle" with` and `without` in two fresh rooms with the same seed.
`road_mask_probe.py compare without/server_log.txt with/server_log.txt` compares the first attempt in both rooms.
The probe reads terrain before and after `DrawRoads` and reads packed flags as soon as the node grid exists.
On seeds 12346, 81731 and 580927, drawing changed 1, 22 and 10 impassable tiles to dirt.
It set bit `0x2000` on 4,651, 4,436 and 5,162 tiles respectively.
On seed 81731 roads were present in all three native attempts.
The first two later failed the required monkey queen check.

With default roads, the complete generation files for seeds 12346, 81731 and 9302147 matched the native records.
Seed 9302147 was held out until the Rust file was frozen.
Both generators accepted its third attempt and produced 2,110,584 identical bytes after normalizing the session ID.
In seed 81731's second attempt, a link between a clearing and a plain crosses two landmasses in the same task.
The engine omits that road before drawing it or choosing room entities.
Seed 4319701 exhausted all five attempts on both generators.
Their map sizes were 340, 327, 373, 376 and 383, with a missing junk pile on the third attempt
and a missing monkey queen on the other four.

## Native Room Inputs

Six fresh, offline rooms on build 763928 exercised the same stock small surface without roads.
Four ran with no named preset, only a settings preset, only a world generation preset, or both.
The last three started with a literal `leveldataoverride.lua` containing custom display text.
The host reproduced each full `shardindex.world.options` table, with 18, 23, 23 and 22 fields respectively.
The two remaining rooms had the same enabled local witness Mod in their shard configuration.
Its world generation and runtime scripts ran with `MISC.mods_enabled=true` and stayed inactive with `false`.
A separate native room at seed `12346` set only `world_size=small`.
Its shard index and second save both contained `roads=default` and `season_start=default` from the forest location.

A native forest and cave pair used directories `surface` and `world-2`, announced names `Master` and `Caves`,
and shard IDs 1 and 7.
Its `shardindex.world.options` tables contained 22 and 20 fields respectively.
The indexes use the preset names `Survival` and `The Caves`.
The initial worlds save the task set names `Together` and `Underground`.
The seven cave generation overrides were identical in the index and the world's saved topology.

On the Linux server the Small, Medium, Large and Huge menu entries set minimum sides of 50, 400, 425 and 450 tiles.
The Large menu entry writes `default`, and the literal `large` uses the same dimensions.
At seed `12346` the medium, default, explicit large and huge roadless worlds were 437, 438, 438 and 450 tiles across.
Every field and entity of each first save matched Rust after replacing the session identifier.
For seed `694927`, the Rust files for both the default roadless forest and the unmodified survival preset
were saved before running independent native rooms.
Both native saves were 425 tiles across and matched all 2,598,714 and 2,553,173 canonical bytes respectively.

## Opening World Records

Seeds 342893 and 427153 used small roadless forests with classic and highly random starting resources.
The Rust worlds were frozen before running the original server.
The classic forest succeeded on attempt one at 370 × 370 and the highly random forest on attempt four at 366 × 366.
After matching the session ID, the complete canonical records matched all 2,004,133 and 1,974,442 bytes respectively.

`opening-state.json` contains records from the first native saves of small roadless survival forests.
With seed 12346 the four-season choice selected summer, while `autumn|spring` selected autumn for seed 81731.
To reproduce the random words, instrument a private `forest_map.lua` just before the `season_start` choice.
Print two successive `math.random()` values with `%.17g` and multiply each by `4294967295`.
A separate run for 12346 sampled the first value after the unmodified choice and found the second word again.

The main save holds the opening season and the two pocket dimension containers.
The `.meta` sidecar held empty clock and season tables for each starting season.
A room with shard IDs 1 and 7 produced separate seeds and sessions in save 2 on both shards.
Neither main save contained a shard ID or clock at this stage.

The Rust engine generated a small, roadless seed 12346 into a new single-shard room named `Oakland`.
Its initial #2 matched the native generation record in every section and prefab group.
The stock 763928 server loaded #2 offline, reported seed 12346 and day zero, and saved #3.
After shutdown it loaded #5 from the same session and saved #6.
Both game processes exited successfully.
The runtime created #8 on the test copy, while the original delivery still contained only #2.

A stock small forest (seed 12346, shard 1) and cave (seed 12347, shard 7) supplied two independent native #2 saves.
Rust re-encoded both and published new shard indexes and configurations from a room that had already reached #8.
The new room and raw export each contained only #2 and its native sidecar for each shard.
The directories were `surface` and `world-2`.
Their advertised names were `Master` and `Caves`, which stock portals look up.

On both the native room and the Rust delivery, all ten pairs resolved to the opposite shard and matching portal ID.
The cave exits were active and the surface entrances were sealed.
A gold axe with 37 uses went up through cave exit 1 via `worldmigrator:Activate`.
It arrived at the matching surface entrance, which opened.
After a coordinated save and clean shutdown, both shards loaded #5 in their original sessions.
Entrance 1 remained open and the same axe travelled back through it to cave exit 1.
All four game processes in each run exited successfully.
`tests/rust/native_portals.py` repeats the check across the first two boots in the native acceptance matrix.

The Rust CLI generated the two shards from seed with `map generate --engine rust`.
The roadless forest (12346) and small cave (318735) each succeeded on attempt one.
The native #2 files measured 2,666,757 and 2,159,250 bytes, respectively.
Build 763928 loaded the pair, resolved all ten portal IDs, and carried the axe through portal 1 in both directions.
The return trip used the original sessions after loading #5, with the opened entrance and the 37 uses preserved.
The two coordinated saves wrote #3 and #6 and all four processes exited cleanly.
Both writers enabled player path encoding on the forest where the INI omitted the setting.
Both preserved the cave shard's explicit `encode_user_path = false`.

## Cave Story and Terrain

`cave.json` records the first attempt for a small `DST_CAVE` world without Mods.
The graph hash uses the same task, node, directed edge and layout rows as the forest.
Initial and framed site hashes sort by node ID and record each coordinate's binary32 bits.
Use `GetSite` after `WorldGen_VoronoiPass(100)` and after tile conversion for these two observations.
The three terrain hashes use direct `GetTile` reads after conversion, island separation and forced connectivity.
To sample packed variations, stop a separate run at the chosen phase.
Call the stock `SaveEncode` and `CreateNodeIdTileMap` functions and read the second value from `GetEncodedMap`.
Decode the base64 and skip the nine-byte header before hashing.
The terminal RNG sample is taken before calling the encoder.
All three terrain grids and packed variations matched for seed 574831.
Two seeds had predictions frozen before their dedicated servers ran.
Seed 318735 covered the graph and both sets of site positions.
Seed 693851 covered connected tiles and packed variations.
The latter case covered all 142,884 cells.
The five tables and the initial node ID grid from `SaveEncode` also matched for seeds 731917 and 659703.
The latter was predicted before the native run and covered 362 nodes, 394 directed edges and all 198,916 cells.
When observing with Klei's JSON encoder, normalize empty tag lists to the save reader's empty table before hashing.

For seeds 12346 and 318735, `cave_population_probe.py entities` instruments `map/room_functions.lua`
and `custom` instruments `map/forest_map.lua`.
Run both in the same private room and pass the shard log to `cave_population_probe.py summary`.
The result covers all terrain IDs and occupied bits, the ordered custom room entities
and the next random word directly from the seed.
Use direct `GetTile` and `IsTileReserved` reads here.
Calling `GetEncodedMap(false)` early changed 28 tiles in one cave,
so sample packed flags only at the end of a separate run.

The cave `maze` entries cover the end of maze generation, immediately before `GlobalPrePopulate`.
Read the terrain without calling the encoder, then record the packed flags and the next random word in a terminal run.
The entity hash sorts prefab names and preserves insertion order within each group.
Each row contains the prefab name and a NUL byte, binary64 little-endian x and z, and sorted compact JSON properties
followed by a newline.
These two seeds also exercise an empty residential maze and different archive layouts.

The cave `ground_layouts` entries use the same digest format as the surface samples.
In both native caves, `GlobalPrePopulate` found no one-shot wormhole blockers.
After the mazes, `ConvertGround` placed 131 of 172 layouts for seed 12346, adding 1,180 entities.
Seed 318735 placed 110 of 124 layouts and added 1,239 entities.
The checks cover room order, layout origins, saved entity positions and properties, both terrain layers and the next
random word. Each pair of layers was sampled in a separate run stopped right at the stage boundary.

For ordinary room population, generate each seed with `population_probe.py rooms` and `finish`.
Run `population_probe.py summary` on the shard log.
Rust follows the same seed through room tiles, mazes, ground layouts and cleanup before populating the rooms.
The reference covers room order, candidate counts, every prefab and position, saved properties and the next random word.

Seed 12346 succeeded on its second attempt under both size settings.
Rust matched both complete files, measuring 431 × 431 on small and 425 × 425 on the menu default.
For seed 4610731, the Rust result was frozen before running the server.
The first cave lacked one of two required atrium pillars, and both backends produced the same 533 × 533 world on retry.
Seed 10541 exercised both `MilitaryPits` and `Residential2` in one successful attempt.
Its frozen result matched the first native save and the digest from an independent repeat.

The default-size cave for seed 4827569 matched the prediction frozen before the server ran, including all 9,802 entities.
Seed 318735 matched all five complete saves on its first attempt at each size.
The grid sides were 391 for small, 461 for medium, 465 for both `default` and `large`, and 467 for huge.
The two 465-cell files differed only in the saved `world_size` string after normalizing the session ID.

## Generation Retries

The small cave with seed 12346 logs one inner retry before producing the reference world.
To reproduce exhaustion, enable a temporary local Mod with this `modworldgenmain.lua` in a fresh room.

```lua
if GLOBAL.WorldSim then
    GLOBAL.require("map/forest_map").Generate = function() return nil end
end
```

On build 763928, four retry messages and one give-up message precede `RESTARTING GENERATION`.
The dedicated server starts another `GenerateNew` call and continues until the job deadline.
The number of outer restarts observed depends on when the process stops.

## Rust Terrain Throughput

With the release SDK installed, run each worker count in a fresh process.

```sh
python tests/worldgen/bench_terrain.py --first 20000 --count 24 --jobs 1
python tests/worldgen/bench_terrain.py --first 20000 --count 24 --jobs 4
```

The default stage stops after land connection.
Use `--stage complete` for full surface generation with retries.
Compare the error list and ordered tile digest before comparing throughput and peak process memory.

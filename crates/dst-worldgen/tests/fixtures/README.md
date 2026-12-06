# Native World Generation Reference

The fixtures record observed outputs from unmodded Linux dedicated servers.
Keep the build number with each measurement because seasonal events can change generation for the same seed.

## Build 765779

The Linux x86-64 reference used `quay.io/wh2099/dst-server@sha256:aed7154f8cbba22a0ebda4d6baaa1fe9e15efa276cb50ce7ec4377307e18f09c`.
The installation reported `765779` in `version.txt` and the script checkout was `7694d415`.
Hallowed Nights is inactive by default.
The starting flower, room contents and four resource boons all affect subsequent random draws.
The cave generator shares those boon definitions.

`menu-765779.json` records the extra defaults written by the world creation menu.
Use the private script procedure below with `reference_probe.py` in `menu` mode.
Each `WORLDGEN_MENU` line reports the location, key and JSON value for a stock master shard.
Remove the keys already in the stock level's overrides and the separately selectable forest `prefabswaps_start`.
Use a fresh unmodified bundle for actual world comparisons.
With only `leveldataoverride.lua`, the full menu samples contained 196 forest overrides.
The master cave had 130 overrides and the secondary cave had 126.
The secondary cave inherits the master's shared settings and omits the four seasonal lengths.

`native-765779.json` contains the current ground layout, population, ocean and complete world observations.
For each `complete_worlds` entry start with a small roadless forest, or a small cave for `DST_CAVE`, and apply its `overrides`.
Run the dedicated server in a fresh offline room with `map generate --stage at-generation` and save the selected snapshots.
Compare the seed, build and first successful attempt before comparing the world.
Decode the original world with `GeneratedWorld::from_bytes`.
Replace only `meta.session_identifier` with `0000000000000000`.
Compute the SHA-256 digest of `GeneratedWorld::to_bytes`.
The tests check that the direct writer and the record writer both reproduce these bytes.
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
When the first `GenerateNew` call exhausts all five attempts, there is no first save to hash.
Check the retry counts in the native log separately.
A timeout alone does not prove exhaustion.

The Rust CLI replayed 2,247 inputs against recorded results from build 765779.
For 1,345 forests and 800 caves, the normalized save digest, map width and successful attempt number matched.
Both engines exhausted the first five attempts on the other 102 inputs, as confirmed by native retry counters.
These inputs include targeted cases and do not estimate the failure rate for arbitrary seeds.

A separate Lua 5.1 check covered at least one successful save for each of 240 forest and 120 cave configurations.
It crossed five size values, eight starting season settings and three starting resource settings.
We tested both `default` and `large` explicitly, and both road settings for forests.
After checking each session ID, we excluded it and compared all keys and values in the world and companion `.meta` tables.
For 191 configurations we reused earlier Lua comparisons.
The final CLI reproduced their recorded digests, widths and attempts.
The two samples overlap.

The separate `after-selection` probe below consumes an extra draw and cannot supply a full-world digest.
Seeds 881267289 and 2626277707 (classic resources) each saved on attempt two.
The first skips a missing random layout, while the second shuffles a task past the end of the optional list.
Seeds 915524210 and 1008287247 exercise the first and second area draws in `GetRandomFromLayouts`.
The original server instead raises a Lua error when selecting a destination task for seeds 972084948 and 547664888.
Seed 3898711524 reaches `FindMainlandNodesForNewRegion`.
The comparator in `storygen.lua:754` receives a nil bucket.
These cases distinguish a missing entry that Lua skips from a missing entry that it dereferences.

`cave.json` retains the earlier story and terrain observations.
The maze, custom tiles, ground layouts and population for 12346 and 318735 were rechecked on 765779.
`opening-state.json` uses the current build stamps and retains the earlier observations of initial seasons and world entities.
The unchanged early generation stages still use `native-763928.json`.

### Build 765779 Timings

Both release binaries targeted 765779 with Rust 1.100.1 on one pinned Ryzen 9 9950X core.
The baseline already included the new seasonal event settings and resource tables.
After one discarded pair, 31 paired runs alternated execution order, starting a fresh process for each binary.
The table gives medians in milliseconds for each stage.
Each six-world row sums the six measurements in a run before taking its median.
The set includes small roadless forests 12346, 81731 and 947801, and small forest 12346 with roads.
The two small caves use seeds 318735 and 12346.
The separate cave 20011 spends much of its time solving a layout with coincident sites.

| Stage | Before | After |
| --- | ---: | ---: |
| Generate six worlds, including retries | 184.228 | 177.418 |
| Encode six saves | 5.323 | 5.149 |
| Generate and encode six worlds | 189.522 | 182.630 |
| Project six maps directly | 9.365 | 2.471 |
| Read six saved maps | 17.171 | 15.528 |
| Generate cave 20011, including retries | 239.446 | 67.047 |

Both projections requested all three auxiliary grids, topology and roads.
Each read measurement averages four decodes of a save in memory.
The encoding results include the first allocation of the output buffer.
For roadless forest 81731, encoding alone rose from 0.700 to 0.901 ms.
Generation plus encoding fell from 15.323 to 15.070 ms.
A separate nine-pair test ran five rounds per process.
Median encoding times for that forest over rounds two through five were 0.662 and 0.580 ms.

An export of 24 copies of the same native forest save and its metadata wrote 60,604,776 bytes on tmpfs.
Across 11 paired CLI runs, median peak RSS fell from 75.13 to 23.21 MiB and time fell from 49.994 to 38.869 ms.
The SHA-256 hashes of all 48 files matched their sources.

The layout solver was checked independently against its previous implementation.
We recorded the starting positions, graph, pass count and final positions for 6,443 layouts from 2,032 inputs.
All 1,829,043 final positions agreed bit for bit with the scalar, AVX2 and AVX-512 solvers.
On 36 seeds we also compared the selected site, updated position, gradient and energy after each of 887,954 selections.
All agreed.
The 34 layouts that originally took over 40 ms ran in 3.12 s combined, down from 5.57 s across nine paired trials.
These deliberately slow cases overrepresent repeated moves at a single site.
Ordinary layouts benefit much less.

For caves 20006 and 20019, the longest intervals between cancellation checks were 2.63 and 2.83 ms of thread CPU time.
These are the maxima over eight complete runs per seed, including retries.
They do not bound elapsed time on a busy worker.

## Build 763928

The following historical measurements describe build 763928 unless otherwise indicated.
The original 19 complete world digests for that build are in the version of `native-763928.json` at commit `3522b84`.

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
- `normalized_native_world_sha256` hashes the complete native world file.
  Replace its only `session_identifier="<session>"` entry with `session_identifier="SESSION"`.
  All three cases produced identical normalized bytes on an independent repeat.
- `complete_worlds` hashes every field returned by the native `GenerateNew`, including all prefab groups.
  Read the original Lua values with `GeneratedWorld::from_bytes`, preserving numeric keys, string keys and numbers.
  Set `meta.session_identifier` to the string `0000000000000000` and hash the bytes from `GeneratedWorld::to_bytes`.
  For small roadless forests, seed 12346 succeeded on the first attempt and 947801 on the fourth.
  An independent first world file for seed 12346 produced the same complete hash.
  For seed 816007, the complete Rust output was saved before the native run.
  The original server retried after its 348 × 348 forest lacked a monkey queen, then saved a 366 × 366 forest.
  Both its return value and first save matched all 1,922,626 normalized bytes, including 10,844 entities in 231 groups.
  Each optional `overrides` object changes the listed settings on a small roadless forest with the usual autumn start.
  Seed 12346 with `season_start="winter"` reproduced the entire native save with snow and 20 days left in winter.
  Build 763928 loaded this Rust-generated playable room's first save on cold start.
  The server reported winter, full snow cover and one multiplayer portal, then shut down normally.
  A separate native run for 81731 with `winter|summer` also chose winter and matched the Rust output byte for byte.
  For seed 379143, the Rust file was frozen before running the native server with all four starting seasons enabled.
  The server retried after lacking a bishop sculpture once and a monkey queen twice.
  Its fourth attempt started in autumn and matched all 2,083,337 bytes of the prediction.
  Seed 580927 exposed a road between rooms on different landmasses.
  After excluding that road, the complete fourth attempt matched the native forest with roads and four starting seasons.
  Its SHA-256 is `0d85ad6b6971041b7616d5cc5c3493ffcfc927dd318d02d69d3ccc5a72a29f44`.
  A fresh prediction for 1530791 combined roads with a choice of winter or summer.
  The native server retried once after missing `charlie_stage_post`, then started a 407 × 407 forest in summer.
  The first native save matched all 2,370,379 bytes of that prediction.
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

## Offline Map Reads and Rendering

The release Python wheel read the native 2,542,165-byte forest snapshot for seed 12346 on Xeon Platinum 8268 core 40.
After one warmup, 15 reads from tmpfs took a median of 7.23 ms for terrain alone.
Selecting all four grids, roads, topology, adjacency, the multiplayer portal and wormholes took 10.66 ms.
Rendering the selected 441 × 441 view with roads and both prefab markers took 2.37 ms for SVG, 1.80 ms for PNG
and 7.70 ms for JPEG, including image encoding.
The three outputs used 213,442, 49,189 and 64,559 bytes respectively.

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

The `DST_CAVE` entries in `complete_worlds` use the same session normalization as the surface saves.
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

## Simulation Tick Intervals

Copy the same offline surface snapshot afresh for each trial.
Set `pause_when_empty = false` under `[GAMEPLAY]`.
Install `tests/worldgen/tick_sample.lua` as the `modmain.lua` of a local server-only mod and enable it on that shard.
The sampler skips 120 ticks, then records 900 adjacent intervals using the engine profiler's `walltime()`.
It writes the data to the game log after the window ends.
The interval includes scheduler wait and simulation work.

Run each generation worker in an independent offline server process, using the same small forest seed and settings.
Give it a fresh cluster and restart generation after every complete world snapshot.
Let each worker finish a world before starting the measured room.
Keep workers active until the room prints `WORLDGEN_TICK_END`.
Use worker counts 0, 1, 2, 2, 1, 0 and aggregate logs from trials with the same worker count.

```sh
python3 tests/worldgen/tick_intervals.py ./trial-A/surface/server_log.txt ./trial-B/surface/server_log.txt
```

The report uses nearest-rank percentiles and counts intervals longer than 1.5 nominal tick periods.

On build 763928, the room and workers shared two physical cores on one host.
The room had a quota of one CPU and each worker had a quota of half a CPU.
The room used the original seed 12346 small forest snapshot and had zero players.
The two trials per workload yielded 1,800 intervals per row at a nominal 33.333 ms per tick.

| Workers | p95 (ms) | p99 (ms) | Intervals over 50 ms | Completed worlds/min |
| ------: | -------: | -------: | -------------------: | -------------------: |
|       0 |   33.705 |   34.660 |                    1 |                    0 |
|       1 |   34.605 |   35.820 |                    2 |                 2.11 |
|       2 |   35.358 |   37.442 |                    1 |                 4.83 |

All tick numbers were consecutive.
Throughput counts every completed forest, including warmup, from first job start to last completion in each trial.
One worker completed six forests in 170.68 seconds and two workers completed twelve in 149.21 seconds.

### Concurrent Rust Terrain Generation

The optimized CPython 3.15 wheel generated connected land in a second container while the offline room ran.
The measured wheel had SHA-256 `97d58aa11eb005e1547281e59b61ce28b2e38501e7d6aed25bbef4dfdcb972ff`.
Each of the six starts used an identical copy of the seed 12346 save.
Both containers had affinity to physical cores 10 and 46 on the same NUMA node of a shared host.
The room had a quota of one CPU.
The Rust process had a quota of half a CPU for one worker thread and one CPU for two threads.
Each process started at seed 20000, generated successive seeds, and hashed the bytes of every successful grid.

| Threads | Tick p95 (ms) | Tick p99 (ms) | Intervals over 50 ms | Successful grids | Window (s) | Grids/s |
| ------: | ------------: | ------------: | -------------------: | ---------------: | ---------: | ------: |
|       0 |        33.916 |        34.977 |                    1 |                0 |     59.976 |   0.000 |
|       1 |        34.475 |        36.154 |                    2 |               24 |     59.975 |   0.400 |
|       2 |        35.704 |        36.797 |                    0 |               95 |     60.024 |   1.583 |

Each row covers 1,800 consecutive intervals in two trials with zero players.
Every completed seed inside the measured windows yielded a grid.

Use the same 0, 1, 2, 2, 1, 0 trial order and provide enough seeds to keep the workers busy.
Start the room after the batch produces its first grid.
Timestamp the room's begin and end log markers with the host's monotonic clock.
Count the worker's published completion times inside that window.

```sh
python tests/worldgen/bench_terrain.py --stage connected --first 20000 --count 256 --jobs 2 --completion-times
```

### Concurrent Complete World Generation

These tick trials used the wheel from before the spring force cache,
with SHA-256 `45aee38a2d983317243ae477ff913673bdd21e133a7cad521c3bf731499fe534`.
With `--stage complete`, the same command generated small roadless forests starting at seed 20000.
Each job ran through population and any retries, then returned a map whose tiles were hashed in memory.
Six fresh copies of the same empty room ran on CPUs 10 and 46 with the same order and quotas as the connected case.
Each row pools 1,800 consecutive tick intervals and counts successful worlds returned inside the two sampling windows.

| Threads | Tick p95 (ms) | Tick p99 (ms) | Intervals over 50 ms | Successful worlds | Window (s) | Worlds/s |
| ------: | ------------: | ------------: | -------------------: | ----------------: | ---------: | -------: |
|       0 |        34.258 |        35.467 |                    1 |                 0 |     60.017 |    0.000 |
|       1 |        34.437 |        35.702 |                    1 |                28 |     60.012 |    0.467 |
|       2 |        34.946 |        37.022 |                    3 |                49 |     60.016 |    0.816 |

## Complete Forest Generation

The original comparison ran each stock 763928 small roadless forest twice per backend on CPU 40 of a Xeon Platinum 8268
with a one-CPU quota.
The second run reversed the backend order for each seed.
Every field and entity matched the first native snapshot with its session ID supplied to Rust.
The native repeats also matched after normalizing the session ID.

| Seed | Successful attempt | Dedicated server (s) | Release Rust (s) |
| ---: | ---: | ---: | ---: |
| 12346 | 1 | 4.180–4.308 | 0.368–0.372 |
| 81731 | 1 | 3.159–3.192 | 0.245–0.259 |
| 947801 | 4 | 15.046–15.112 | 1.196–1.208 |

Time the native stdout pipe with a monotonic clock from `GenerateNew` entry to the log after `AddWorldEntities`.
Time `vanilla::surface_world(seed, session, &SurfaceOptions::default())` and `world.to_bytes()` separately.
The game packs the rasters during generation and returns formatted records from `DataDumper` after entity injection.
Rust packs the rasters and assembles the complete file in `to_bytes()`.
Including these steps, the four first-attempt runs took 15.197 s in the game and 1.286 s in Rust (11.82×).
The two fourth-attempt runs took 30.376 s and 2.431 s respectively (12.49×).
Native startup to the first marker took 4.52–7.77 s.
The complete snapshot appeared on tmpfs 0.17–0.22 s after `GenerateNew` reached its return, sampled every 20 ms.
The table excludes process startup, final record encoding, snapshot readback and verification.

The following runs include all attempts, entity placement and final encoding, through `DataDumper` or `world.to_bytes()`.
The game column retains the two original dedicated runs per seed and excludes startup.
The Rust columns give medians from six measurements per seed on CPU 40 of the same Xeon Platinum 8268.
The previous and updated Rust 1.100.1 release binaries ran in the order A, B, B, A.
Each invocation warmed all five worlds once before three measured rounds.
The ratio divides the mean game time by the updated Rust median.

| Map and seed | Attempt | Game (s) | Previous Rust (s) | Updated Rust (s) | Game / updated Rust |
| --- | ---: | ---: | ---: | ---: | ---: |
| Forest 694927, roads | 1 | 4.829–4.834 | 0.221 | 0.148 | 32.6× |
| Cave 318735 | 1 | 2.134–2.632 | 0.217 | 0.182 | 13.1× |
| Cave 12346 | 2 | 4.287–4.509 | 0.379 | 0.315 | 14.0× |

Small roadless forests 12346 and 947801 improved from 0.258 to 0.175 s and from 0.783 to 0.534 s, on attempts one and four.
Both Rust binaries produced identical complete save bytes for all five timed worlds.
All 19 canonical game save digests and attempt counts for build 763928 matched.
In 70 additional configurations, 68 complete save digests covering 858,800 entities matched the previous implementation.
Two exhausted all five attempts with the same errors.
All 7,062 site positions in 16 additional layout cases matched at double precision.
The portable solver also reproduced all coordinates in 15 captured graph inputs.
Across six rounds of the five timed worlds, spring layout accounted for 1,443 of 2,285 CPU samples before the change
and 1,202 of 1,661 after it.

The installed Python 3.15 SDK generated batches of 24 and 64 small roadless forests starting at seed 20000.
Four fresh processes per configuration ran in the order previous, updated, updated, previous.
One worker used CPU 40, four used 32, 34, 36 and 38, and eight used the even-numbered physical cores from 16 to 30.
Each process consumed the default in-memory views and hashed their terrain in input order.
Both installed extensions matched the libraries inside their respective wheels.
All digests, attempt counts and errors matched for each input range.
Seed 20016 exhausted all five attempts in every batch and its CPU time is included in throughput.

| Seeds | Workers | Previous worlds/s | Updated worlds/s | Previous peak (MiB) | Updated peak (MiB) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 24 | 1 | 2.09–2.14 | 2.95–2.98 | 61.7–61.9 | 55.5 |
| 24 | 4 | 6.27–6.38 | 6.14–7.74 | 95.8–97.5 | 74.4–75.7 |
| 64 | 4 | 6.58–6.94 | 8.84–9.34 | 105.8–107.0 | 75.1–76.0 |
| 64 | 8 | 10.35–11.18 | 12.71–13.67 | 147.8–152.5 | 104.6–105.0 |

Training a separate wheel on 12 worlds and applying the profile to `dst-worldgen` saved a median 1.07% of process CPU.
Eight paired runs alternated the ordinary and profiled wheels on eight other worlds, with a range of 0.20–2.69%.
The training and optimized builds took 256 and 241 seconds with warm dependencies.
The tables use the ordinary release build. [Rust compiler PGO workflow](https://doc.rust-lang.org/rustc/profile-guided-optimization.html).

```sh
python tests/worldgen/bench_terrain.py --stage complete --first 20000 --count 24 --jobs 4
```

For seed 20016, the SDK cancelled one in-flight surface after it had consumed 75 ms of process CPU.
In two runs on one core, the worker consumed a further 872–881 ms with the previous implementation and 72–73 ms
with the updated one.
Both returned after the worker stopped and left the requested snapshot directory absent.

### Generating a Forest and Cave Together

The release CLI generated forest seed 694927 with roads and wrote both initial snapshots to tmpfs on CPUs 32 and 36.
Each time below is the median of four runs per build after warmup on the same Xeon Platinum 8268.

| Cave seed | Cave attempt | Sequential shards | Parallel shards |
| ---: | ---: | ---: | ---: |
| 318735 | 1 | 392 ms | 227 ms |
| 12346 | 2 | 517 ms | 369 ms |

Both builds produced identical complete snapshots after normalizing the session ID.
For the first pair, peak process memory rose from 43.5 to 60.8 MiB across two runs per build.
On CPU 44 alone, computing four exact gradient lengths together reduced total generation time for the five worlds above
from 1.281 to 1.253 s, or from 1.331 to 1.303 s including save encoding.

### Searching for Two Cave Regions

On one core, the Python SDK checked the task lists for seeds 0 through 249999 in 1.72 s.
Of those, 45,476 contained both `MilitaryPits` and `Residential2`.
The task list is fixed before the first generation attempt.

For seeds 150000 through 150063, an exhaustive run generated each cave through success or exhaustion
and checked the saved topology for both regions.
The Rust checkpoint checked the same condition on the selected tasks, dropped 56 seeds before layout,
and continued normal generation for the eight candidates.
Two runs per method in the order A, B, B, A on CPU 4 took 43.98–45.30 s with exhaustive generation
and 12.35–12.67 s with the checkpoint.
Both returned the same eight seeds, successful attempt numbers and byte-identical complete saves.

## Rust Terrain Throughput

The terrain measurements below predate the spring force cache.
On build 763928, small roadless forest seeds 12346, 81731 and 947801 each ran twice in alternating backend order.
Both backends used CPU 40 of a Xeon Platinum 8268 under a quota of one CPU.
The first attempt in each backend produced the reference tile SHA-256 for every seed.
The worldgen VM's `GetTimeReal()` advanced by 1,000 ms about once per second.
Native timing used monotonic timestamps on the same log pipe at `GenerateNew` entry and just after `ForceConnectivity`.
The release wheel was timed around `await maps.surface_terrain(seed, stage="connected")` after warmup.
Native took 1.050–1.281 s per grid and Rust took 0.183–0.281 s, totaling 7.006 s and 1.325 s respectively (5.29×).
The timings exclude script preparation, native startup to the first probe (4.63–4.76 s), tile readback and hashing.

The release Python extension generated connected land for 24 seeds starting at 20000.
Each result was hashed as little-endian terrain IDs. All four runs produced the same ordered SHA-256.
The worker process had affinity to four physical cores on one Linux host.
Each row covers two runs in the order 1, 4, 4, 1. Resident memory includes Python and the Rust worker threads.

| Workers | Successful land grids/s | Peak process memory |
| ---: | ---: | ---: |
| 1 | 4.11–4.15 | 41.8–42.4 MiB |
| 4 | 14.93–15.03 | 45.6–45.9 MiB |

With the release SDK installed, run each worker count in a fresh process.

```sh
python tests/worldgen/bench_terrain.py --first 20000 --count 24 --jobs 1
python tests/worldgen/bench_terrain.py --first 20000 --count 24 --jobs 4
```

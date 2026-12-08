# Maps and World Generation

Read an existing room, an imported cluster archive or a single native world file on the host that holds it.
By default, reads select the latest complete snapshot in the shard's current session and run outside the game process.
Use `--snapshot` to require an exact number.
When reading an archive, the SDK reads the selected shard index and world file after checking its directory.
Solid and sequential compression may require decompressing earlier members as the reader advances.
Each native world file is limited to 128 MiB.
Reading or writing a complete world allows up to 1,000,000 Lua values across all records.
Map projections count only the values they visit, so unselected entity groups do not use that allowance.
An explicit refresh requests one coordinated save and returns each shard's session and snapshot.
To prevent rollback, a save or refresh returns `conflict` if a secondary snapshot is ahead of the master.
A paused room rejects the save.
With `pause_when_empty=true`, a player can join to resume the simulation before a refresh.

```sh
dst-server map read /srv/dst/299 --shard forest
dst-server map render room-299.7z --shard forest --output forest.svg
dst-server map render saved-world --output forest.png \
  --overlays '{"roads":true,"prefabs":["multiplayer_portal"]}'
dst-server map compare earlier-world later-world
dst-server map compare left-world right-world --region '{"left":[0,2],"right":[1,0],"size":[10,20]}'
```

The default view owns the terrain and its local ID dictionary.
Use `fields` when reading a view to retain roads, named prefabs, topology or auxiliary grids.
Reading `nodeidtilemap` also retains its node dictionary for comparing two views.
In Python, `view.tiles` and `view.grid("tiledata")` return one grid as row-major little-endian u16 bytes.
A selected auxiliary grid absent from the snapshot returns `None`.
Use `view.entities("cave_entrance")` to read the selected prefab's positions and references on their own.
The `view.roads`, `view.topology` and `view.adjacency` properties return individual selected layers.
Roads retain their numeric keys, including gaps.
The CLI render command selects the layers its overlays need.
Map coordinates increase to the right along world x and down along world z.
Each grid cell occupies one logical pixel.
Roads show the saved control points and prefab markers show the saved world coordinates.
PNG preserves the preview colors, SVG preserves the terrain runs, and JPEG provides a compact image for sharing.

```python
from pathlib import Path
from dst_server import maps


async def preview(room: Path, output: Path) -> None:
    view = await maps.read_map(room, shard="forest")
    patch = {"x": 2, "y": 3, "width": 2, "height": 1, "tiles": ["GRASS", "ROAD"]}
    output.write_bytes(await view.render("png", options={"patch": patch}))
```

A patch uses names in the map's dictionary or an explicit `{"palette":{"1":"GRASS"},"indices":[1,1]}` as its `tiles`.
It affects only the preview.
Terrain comparisons match tile names across files and report unknown cells separately.
A wormhole comparison resolves file-local entity IDs to their endpoints.
`map compare-generated LEFT RIGHT` compares two initial world files from the same build.
An exit code of zero means the comparison ran successfully.
Check that both `sections` and `prefabs` in the JSON report are empty.
Lua table keys can appear in any order.
Entity indices within each prefab, IDs, references and the initial season must match.
The comparison ignores a new `meta.session_identifier` only when no other string in either file refers to its own session.
Check the companion `.meta` files and test loading a playable room separately.
Identical records do not guarantee the same runtime events after loading.

## Store and Share a Map

CBOR (`.cbor`, `application/cbor`) stores one shard's selected map view.
Use the same file or bytes with the CLI, Rust or Python.
Reading a stored view restores all the fields it contains.
Select the fields when reading the original world or generating its map.

```sh
dst-server map read saved-room --shard forest --fields '{"roads":true,"prefabs":["wormhole"]}' --output forest.cbor
dst-server map render forest.cbor --output forest.svg --embed-map --overlays '{"roads":true}'
dst-server map read forest.svg --output recovered.cbor
```

```python
from dst_server import maps

view = await maps.read_map("forest.cbor")
payload = await view.to_cbor()
restored = await maps.MapView.from_cbor(payload)
svg = await restored.render("svg", options={"embed_map": True})
original = await maps.read_map(svg)
```

Rust exposes `MapView::to_cbor`, `MapView::from_cbor` and `MapView::from_svg`.
The CBOR document is a map with named fields matching `MapView`.
Terrain and auxiliary grids are row-major little-endian `u16` byte strings with [RFC 8746 tag 69](https://www.rfc-editor.org/rfc/rfc8746.html#section-6).
Tile and road dictionaries use integer keys, including gaps.
Optional layers carry a `status` of `not_requested`, `missing` or `present`.
A present layer carries its `value`.
An empty entity group is a present layer with an empty array.
Origin, topology, node names and entity references travel with the selected view.

Every PNG, JPEG and SVG carries a short JSON description of its source.
PNG uses the UTF-8 `Description` text chunk, JPEG uses Exif `ImageDescription`, and SVG uses its root `<desc>`.
All three contain the game name and the same fields as `view.origin`.
These are the game build (`build_version`), actual `seed`, `stage`, and the known `shard`, `session` and `snapshot_id`.
Missing fields are omitted and string seeds retain leading zeros.
Rust generation includes a session when the caller supplies one or publishes a native save.
A preview drawn with a tile patch also carries `preview_patch: true`.
Read the original file with `dst-server map image-origin forest.png`, Rust `ImageOrigin::read`, or Python `await maps.read_image_origin(path_or_bytes)`.
A chat preview or re-encoded copy can lose the description.

SVG embedding is opt-in.
The `<metadata id="dst-map">` element contains the original CBOR as a base64 `data:application/cbor` URI.
Overlays and preview patches affect the drawing only.
The 128 MiB map file limit applies to the whole document, including the drawing and metadata in an embedded SVG.
Use `--playable` when the recipient needs a room the game can open.

## Generate with the Dedicated Server

Supply an installation root containing `bin64`, `data/databundles/scripts.zip` and `version.txt`.
Pass the source room's configuration directory.
To start from a preset, call `build_template("pure_survival").save(directory)` from `dst_server.settings`.
The job keeps the configured shard names and game IDs. Use these shard names when supplying seeds.

```sh
dst-server map generate room-config --install /install \
  --seeds '{"forest":12346,"cave":12347}' --stage at-generation \
  --snapshots selected-worlds
```

`after-startup`, the default, waits for the shards to connect and selects a coordinated save after runtime Mods have loaded.
The job sets `pause_when_empty=false` in its private room so an empty world can save.
The published playable room restores the source setting, including an omitted key.
`at-generation` selects each shard's initial native save before runtime initialization.
Fixed seeds are supplied before the game's first random draw.
Each shard reports the actual seed and game build in its map origin.
A Mod can change the requested seed.
Each shard's `attempts` records observed `GenerateNew` calls, finished attempts, retries, exhausted calls and restarts.
An attempt is finished when native generation reports failure or reaches world entity injection.
An unreadable log or a log without recognized messages yields `null`.
Builds 763928 and 765779 can restart generation after a call exhausts its five attempts.
If a running job fails or times out, `details.attempts_by_shard` records the counts observed through shutdown.
Use `--playable new-directory` to retain the complete room for a dedicated server after a clean shutdown.
For a shard with static settings and no active Mods, the job copies only presets named by enabled world overrides.
Active Mods or dynamic Lua settings can select presets at runtime.
The job then copies all `CUSTOM_*.wsp` and `CUSTOM_*.wgp` files directly under that shard's `save/world_presets`.
Check these files before sharing a playable room.
The snapshot selected for viewing can be earlier than the one that the stopped room will load.
Before publishing, the job checks the latest save in each staged shard against the sampled session.
The final world must contain its own matching session ID and numeric save version.
It rejects an incomplete latest save even if an earlier snapshot is readable.
Both engines publish `--playable` rooms for offline LAN use.
Each room has an empty `cluster_token.txt`, a new password and a new cluster key.
To host online, supply the destination's token and set `offline_cluster` and `lan_only_cluster` to `false` under `[NETWORK]`.
Check `cluster_password`, choose whether to enable `internet_broadcasting_enabled` and verify the published ports.
The room uses loopback for shard communication on port 10888, with game and Steam ports starting at 10998 and 27016.
During generation, the worker uses loopback and free LAN ports in the game's range of 10998–11018, one per shard.
For fully offline generation, cache the Workshop Mods and use a worker with only loopback, such as Podman
with `--network=none`.
Use an executable temporary volume for the worker's per-shard game installations.

```python
from dst_server import maps


async def dimensions(source, install, seeds):
    jobs = (
        maps.NativeJob(source, install, seeds={"forest": seed}, stage="at_generation")
        for seed in seeds
    )
    async with maps.generate_many(jobs, jobs=2) as batch:
        async for index, result in batch:
            if isinstance(result, Exception):
                raise result
            view = result["shards"]["forest"]["map"]
            yield index, (view.width, view.height)
```

Use `await maps.generate_native(job)` for one native job.
The batch yields `(input_index, result_or_exception)` in completion order.
Its concurrency limit counts rooms in progress and completed rooms waiting for delivery.
Each request for another result pulls synchronous inputs on the calling thread until the available slots are full.
Keep the iterator nonblocking so it can run on the event loop.
Pass a fresh generator if it uses context variables.
On early exit, the batch closes a generator it started in the same context in which it read the inputs.
Other iterators remain the caller's responsibility.
An input exception ends the iterator and occupies one result slot with its original index and exception type.
Cancellation and process interrupts propagate to the caller.
On a host that also runs players' rooms, run the batch in a separate process with its own CPU quota.
Consecutive jobs with the same source and installation share the gameplay files, Mod contents and verified base scripts.
Each job's timeout includes waiting for another job to finish preparing those inputs.
A timed-out job leaves a shared download running for its owner.
Cancelling a pending `anext(batch)` keeps its undelivered result available to the next reader.
Leaving the async context or calling `await batch.aclose()` waits for server shutdown and pending snapshot writes.
Cleanup can extend past the timeout.
For a batch on the CLI, write one JSON object of shard seeds per line and run this command.
Each object must fit within 1 MiB and specify each shard at most once.

```sh
dst-server map generate-many room-config seeds.jsonl --install /install --jobs 2
```

## Vanilla Generation in Rust

These commands run without a game installation and target Linux dedicated server build `765779`.
That build disables Hallowed Nights by default.
The same seed on build `763928` can produce different layouts, entities and retry counts.

Generate a complete small, roadless surface directly from a seed and mark its wormhole entrances.

```sh
dst-server map surface-world 12346 --output world.png --overlays '{"prefabs":["wormhole"]}'
```

Use `--engine rust` for a stock `SURVIVAL_TOGETHER` forest, a stock `DST_CAVE`, or a room containing both.
Both locations support all four sizes in the Linux game menu.
The Large menu option writes `world_size=default`.
The generator and configuration reader also accept the literals `large` for size and `autumn` for the starting season.
Both literals are preserved in the save.
Forests and caves accept all four individual starting seasons and the game's three random season sets.
Each shard uses its own default, classic or highly random starting resources.
For caves, generation reads the first two entries of `background_node_range` as the stock bounds `{0, 1}`.
Additional safe integers remain in the shard index.
Forests also support stock roads and disabled roads.
Other settings must match the stock defaults for that location, including defaults explicitly written by the client.
The seed-only command uses a small roadless forest with an autumn start.
Each shard gets its own seed and session. Results include the number of attempts through success.
Rust stops after the fifth failed attempt.
For a comparison with the game, select `at-generation` and use the same build, seeds and effective overrides.
The [reference checks](../crates/dst-worldgen/tests/fixtures/README.md#build-765779)
cover retry counts, complete save contents and generation timings.
The [room tick measurements](../crates/dst-worldgen/tests/fixtures/README.md#concurrent-complete-world-generation)
describe the effect of sharing cores under a CPU quota on the earlier build.

Generate a room for a dedicated server from the SDK's two-shard survival template.
For a local client save slot, use the [client-compatible archive export](rooms.md#export-a-room).

```python
from dst_server.settings import build_template

build_template("pure_survival").save("room-config")
```

```sh
dst-server map generate room-config --engine rust --seeds '{"forest":694927,"cave":4827569}' --playable new-room
dst-server map generate-many room-config seeds.jsonl --engine rust --jobs 4
```

Both engines accept `--maps directory` to save the selected views as `<shard>.cbor`.
For one room, `map generate` can combine `--maps`, `--snapshots` and `--playable`.
Use separate new directories outside one another.
The `generate-many` command supports only `--maps` for file output.
It emits `[index, result]` as JSON Lines in completion order.
Each successful room gets a directory named after its zero-based input index.
An existing index directory is preserved and reported as an error for that input.
The CLI continues with the remaining inputs and exits with an error if any failed.

The seed keys are the shard directory names.
When publishing a playable forest and cave pair, the Rust engine requires `[SHARD] name = Caves` in the secondary's `server.ini`.
Stock cave entrances match this name exactly, including case.
The game advertises the primary as `Master` even if its configured name differs or is omitted.
Map previews and snapshots still allow custom names.
With the same configuration in Python, call `await maps.generate_vanilla(source, seeds=seeds, playable=directory)`.
The forest and cave can generate in parallel and publish together after both succeed.
In a batch, `maps.vanilla_rooms(source, inputs, jobs=4)` shares four CPU workers across rooms and their shards.
With `jobs=1`, the shards run in sequence.
The first valid input starts the workers and loads the source configuration once.
If either step fails, valid inputs receive that error with their original indices.

In Python, `await maps.generate_surface(seed, fields=fields)` returns the successful attempt and its `MapView`.
This call accepts a 16-digit hexadecimal `session` to supply an ID independently of the seed.
Use `maps.surface_worlds(seeds, jobs=4, fields=fields)` for a bounded parallel scan of complete worlds.
Each world goes through full entity placement and the native retry checks.
An in-memory view materializes save records only for the prefab groups requested in `fields`.
For `generate_surface`, `surface_worlds` or `surface-world --source`, supply a room with just one forest shard.
Create one with `preset("FOREST").build().save("forest-config")` from `dst_server.settings`.

The Rust batches `surface_worlds` and `vanilla_rooms` return their results in memory.
When stopping early in Rust, call `batch.close().await?` to wait for workers and propagate cleanup errors.
For file output, pass `snapshots=directory` or `playable=directory` to `generate_surface` or `generate_vanilla`.
A playable room requires a source configuration.
Each snapshot includes the world file and companion metadata.
The snapshot directory has no active session index.
Keep `view.origin` and read the file at `<shard>/save/session/<session>/<snapshot_id padded to 10 digits>`.
Reading a single file recovers the saved map, but the shard name and snapshot number belong to its path.
Cancelling a Python generation call or closing its batch stops admission and waits for active workers.
Workers check for cancellation during layout solving and before each new shard, generation phase, retry and publication.
Cancelling `await maps.export_map_snapshots(room, selected, destination)` also waits for cleanup.
Each output directory is published separately.
Cancellation leaves any directories already published in place.
Use the dedicated server for Mods and additional gameplay presets or overrides.

### Working with Rust Records

Call `surface_world(seed, session, &options)?` or `cave_world(seed, session, &options)?`.
Both return the successful attempt number and a `VanillaWorld`.
Call `world.to_bytes()?` before consuming the world with `world.into_map(&fields)?` if you need both outputs.
To edit individual records, keep the bytes alive and use `GeneratedWorld::from_bytes(&bytes)?`.
Serialize the edited records with `to_bytes` and read selected layers with `decode_world`.
To publish original bytes unchanged, give `deliver_room` or `deliver_surface` a snapshot or playable destination.

Room readers return a `MapView` with the selected snapshot in its origin.
Use `SnapshotRef::try_from(&view.origin)?` and `maps::read_snapshot` to reopen that exact path in an exported tree.
The same reference in a running room can point to different bytes after a rollback.

### Inspecting Generation

To inspect an earlier step in the first generation attempt, select one of these commands.

| Command | Result |
| --- | --- |
| `map choose-tasks SEED` | Starting resource variants and ordered tasks. |
| `map choose-layouts SEED` | The set pieces assigned to each task. |
| `map surface-story SEED` | Mainland and lunar room graphs and their layout assignments for a small roadless surface. |
| `map cave-story SEED` | Room graphs and layout assignments on the first attempt of a small vanilla cave. |
| `map cave-terrain SEED` | The small cave's first attempt through terrain, mazes, static layouts or room population. |
| `map surface-roads SEED` | The first road network on a small vanilla surface, with control points in tile coordinates. |
| `map surface-sites SEED` | The two bridges to the lunar island and site coordinates after spring layout. |
| `map surface-terrain SEED` | Terrain and selected entities at a named stage of the first generation attempt. |

For a search that requires particular cave regions, check `maps.choose_tasks(seed, task_set="cave_default")["tasks"]`
before generating the world.
The game chooses this list once per seed and keeps it across retries.
The Rust functions `surface_world_checked` and `cave_world_checked` expose the selected tasks and set pieces
at `GenerationCheckpoint::Level`.
Returning an error there drops the seed before its first story graph.
Continuing uses the same selection and RNG state for normal generation.
Use the successful world for conditions that depend on final positions, distances or entity counts.

In Python, use `await maps.surface_story(seed)` or iterate `maps.surface_stories(seeds, jobs=4)`.
Use `await maps.surface_sites(seed)` when the search needs site coordinates.
These coordinates describe the graph before the game centers it in the tile grid.
For a terrain preview, choose the native stage at which to stop.

```sh
dst-server map surface-terrain 12346 --stage connected --output land.png
dst-server map surface-terrain 81731 --stage ground --output entrances.svg \
  --overlays '{"prefabs":["cave_entrance"]}'
dst-server map surface-terrain 12346 --stage populated --output rabbits.png \
  --overlays '{"prefabs":["rabbithole"]}'
dst-server map surface-terrain 12346 --stage ocean --output sea.svg \
  --overlays '{"prefabs":["monkeyisland_center","boat_cannon"]}'
```

`await maps.surface_terrain(seed)` returns a `MapView` that can be rendered, compared or patched in memory.
Use `maps.surface_terrains(seeds, jobs=4)` to iterate these views as workers finish.
Pass `fields={"grids": ["tiledata"]}` to keep the game's appearance flags for each tile.
The default `connected` stage includes land connections from the first generation attempt.
The `ground` stage places room layouts and their entities, including cave entrances.
The `populated` stage adds the ordinary room populations after isolated tile cleanup.
The `ocean` stage adds the seabed, offshore layouts, ocean creatures and monkey island docks.
It ends before the game pairs wormholes, expands spawner groups and encodes the final terrain.
Request prefab names with `fields={"prefabs": ["cave_entrance"]}` to retain their positions.
An unsupported layout reports its name and room.
From `ground` onward, `nodeidtilemap` identifies the room at each tile.
The `topology` field contains the room polygons, connections and task depths.
For seed 947801 the first 352 × 352 land grid matches the game, which later retries after a missing monkey queen.
For the initial world after any retries, use `map generate` or `maps.generate_vanilla`.
The native reference cases include forest and cave worlds, a retry and a seed reserved for independent comparison.

In caves, `ground` includes the cellular automata, both maze types and ordinary static layouts.
The `populated` stage then adds the cave rooms' other entities.

```sh
dst-server map cave-terrain 318735 --stage populated --output cave.png --overlays '{"prefabs":["pandoraschest"]}'
```

`dst_worldgen::vanilla::world_state::initial_world_network` builds the opening season and winter snow record.
A set of starting seasons takes one draw from the generation attempt after the map is encoded.
`generation_metadata` accepts the host's session identifier when available.
`add_world_entities` supplies the two pocket dimension containers after generation succeeds.

The [terrain benchmarks](../crates/dst-worldgen/tests/fixtures/README.md#rust-terrain-throughput)
give the first-attempt reference seeds and the timing boundaries for land connection.

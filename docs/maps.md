# Maps and World Generation

Use `map read` to inspect a saved world and `map generate` to create a new one from its configuration.
Generation leaves the source unchanged.
The [Rust engine](#vanilla-generation-in-rust) runs by default and needs no game installation.
Select the [dedicated server](#generate-with-the-dedicated-server) explicitly for Mods or a sample taken after startup.
Run Python examples with `await` inside an async function or `python -m asyncio`.

## Read an Existing World

Read a room, a cluster archive or a single native world file on the host that holds it.
For a room or archive, pass the exact shard directory name, such as `Master` or `Caves`.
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
dst-server map read /srv/dst/299 --shard Master
dst-server map render room-299.7z --shard Master --output forest.svg
dst-server map render saved-world --output forest.png \
  --layers default,bosses --exclude roads --prefabs reeds
dst-server map compare earlier-world later-world
dst-server map compare left-world right-world --region '{"left":[0,2],"right":[1,0],"size":[10,20]}'
```

The default view retains terrain, the tile dictionary, roads, and positions and references for built-in map markers.
You can render it repeatedly with different layers without reading the world again.
Set `fields={"layers": []}` when reading or generating a world to keep just the terrain and tile dictionary.
Use `fields={"layers": ["navigation"], "prefabs": ["my_mod_portal"]}` to keep a smaller selection plus a custom prefab.
Topology, adjacency and auxiliary grids still require explicit selection.
Reading `nodeidtilemap` also retains its node dictionary for comparing two views.
In Python, `view.tiles` and `view.grid("tiledata")` return one grid as row-major little-endian u16 bytes.
A selected auxiliary grid absent from the snapshot returns `None`.
Use `view.entities("cave_entrance")` to read the selected prefab's positions and references on their own.
The `view.roads`, `view.topology` and `view.adjacency` properties return individual selected layers.
Roads retain their numeric keys, including gaps.
The CLI adds the fields needed to draw an image when reading a native world.

## Choose Visible Layers

PNG, JPEG and SVG share the same selection rules.
Omit `layers` for `default`, or pass `[]` for terrain alone (`--layers terrain` on the CLI).
Combine presets, categories and individual `prefabs` by union.
Then `exclude` removes matching layers, including explicitly named markers.
Terrain is always visible.
Each SVG category has its own group with an `id` and each entity group has a `data-prefab` name.
Matching numbers identify paired passages.
Gold Big Tentacles mark the Atrium route.
After startup, the game renames these pillars, so the renderer uses nearby Atrium fencing to recognize them.
Hermit Island uses its original location when the world has that topology node.
Select the house prefab by name to show its current position.

| Selection | Contents |
| --- | --- |
| `default` | Navigation and ocean sites, touch stones, Pig King, oasis, Glommer's statue, walrus camps, Moon Stone, Bee Queen, Dragonfly and Antlion sites, Ancient Gateway, Ancient Chest and the Ancient Orchestrina. |
| `navigation` | Roads, portals and wormholes. |
| `ocean` | Hermit Island, Moon Quay portal, Giant Whirlpool and Crab King site. |
| `roads`, `portals`, `wormholes`, `resurrection` | Individual categories, including cave entrances and exits under portals and Big Tentacles under wormholes. |
| `connections` | Lines between reciprocal wormhole or Big Tentacle pairs. Add `wormholes` to show their endpoints. |
| `landmarks`, `bosses`, `structures`, `resources`, `creatures`, `items` | Broader categories, including less common sites and dense groups such as trees. |
| `raw` | Other retained prefabs, including generation markers and explicitly requested Mod entities. |

```python
from dst_server import maps

view = (await maps.generate_surface(694927)).map
standard = await view.render("png")
terrain = await view.render("jpeg", layers=[])
detail = await view.render(
    "svg",
    layers=["default", "bosses", "connections"],
    exclude=["roads"],
    prefabs=["reeds"],
)
```

Rust uses `RenderOptions` with `MapLayer` values, for example `layers: Some([MapLayer::Default, MapLayer::Bosses].into())`.
The CLI also accepts JSON with `--overlays`.
An explicit flag or Python keyword replaces the corresponding JSON option.
A preview can draw only the layers retained in the view.
Naming an unavailable prefab explicitly reports an error.
An embedded SVG retains the source view, including data hidden in the preview.

## Image Coordinates and Scale

All image formats draw world +x to the right and +z up.
This matches the game map at a camera heading of 270°.
The client's initial heading is normally 45°, so the map may still need rotation to line up.
Map dimensions, grids, patches and comparison regions use native tiles in save order.
Each tile spans 4 × 4 world units.
Native row `y` appears in tile row `height - 1 - y` from the top.
Road control points and entities use world coordinates `(x, z)`.
The center of native tile `(i, j)` is at `(4 * i - 2 * width, 4 * j - 2 * height)`.
The image extends half a tile beyond the outermost tile centers.
Rust's `world_to_image(x, z)` returns continuous coordinates `(2 * width + 2 + x, 2 * height - 2 - z)` at 1×.
Multiply both coordinates by the output scale before drawing.
At 1×, a point `(u, v)` lands on zero-based pixel `(floor(u), ceil(v) - 1)`.
This assigns pixel boundaries to the right or above, toward +x or +z.
For example, on a 425 × 425 map the origin projects to `(852, 848)` and marks pixel `(852, 847)` at 1×.
PNG preserves the preview colors, SVG preserves the terrain runs, and JPEG provides a compact image for sharing.

PNG and JPEG default to 1×, the minimum of one pixel per world unit.
A 425 × 425 tile map produces a 1700 × 1700 image at 1× and a 3400 × 3400 image at 2×.
Only the terrain expands in tile blocks.
Roads and entities keep their fractional positions until drawing at the final resolution.
Two objects within one tile can appear separately, though objects within one pixel can still overlap.
Use a positive integer such as `--scale 2` in the CLI, `scale=2` in Python or `scale: Some(2)` in Rust.
The explicit Python argument or CLI flag overrides `scale` in the rendering options.
The raster limit is 67,108,864 pixels.
SVG uses one drawing unit per world unit and the same default dimensions as a 1× bitmap.
Omit `scale` for SVG and CBOR.

```python
from pathlib import Path
from dst_server import maps


async def preview(room: Path, output: Path) -> None:
    view = await maps.read(room, shard="Master")
    patch = {"x": 2, "y": 3, "width": 2, "height": 1, "tiles": ["GRASS", "ROAD"]}
    output.write_bytes(await view.render("png", options={"patch": patch}))
```

Use `await view.compare(other)` to compare maps or `await view.compare_terrain_region(other, bounds)` for a rectangle.
Rendering, encoding and comparison run off the Python event loop.
A patch uses names in the map's dictionary or an explicit `{"palette":{"1":"GRASS"},"indices":[1,1]}` as its `tiles`.
It affects only the preview.
Terrain comparisons match tile names across files and report unknown cells separately.
Comparisons start with terrain and include explicitly requested fields or layers.
A wormhole comparison resolves file-local entity IDs to their endpoints.
`map compare-generated LEFT RIGHT` compares two initial world files from the same build.
Add `--details` to include each world's metadata, starting season and effective overrides.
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
dst-server map read saved-room --shard Master --fields '{"layers":["navigation"]}' --output forest.cbor
dst-server map render forest.cbor --output forest.svg --embed-map --layers roads
dst-server map read forest.svg --output recovered.cbor
```

```python
from dst_server import maps

view = await maps.read("forest.cbor")
payload = await view.encode()
restored = await maps.decode(payload)
svg = await restored.render("svg", options={"embed_map": True})
original = await maps.decode(svg)
```

In Rust, `maps::decode` accepts bytes and `maps::read` opens a path.
`MapView::encode`, `render` and `compare` return `dst_server::Result`.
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
These include the game build, actual `seed`, `stage` and the known `shard`, `session` and `snapshot_id`.
The SDK exposes the build as `view.origin.build`.
The native record uses `build_version`.
Missing fields are omitted and string seeds retain leading zeros.
Rust generation includes a session when the caller supplies one or publishes a native save.
A preview drawn with a tile patch also carries `preview_patch: true`.
Read the original file with `dst-server map image-origin forest.png` or Python `await maps.read_image_origin(path_or_bytes)`.
A chat preview or re-encoded copy can lose the description.

SVG embedding is opt-in.
The `<metadata id="dst-map">` element contains the original CBOR as a base64 `data:application/cbor` URI.
Overlays and preview patches affect the drawing only.
The 128 MiB map file limit applies to the whole document, including the drawing and metadata in an embedded SVG.
Use `--playable` when the recipient needs a room the game can open.

## Vanilla Generation in Rust

Without a source, `map generate` creates a survival world with the client's menu defaults for PC build `768513`.
Each shard starts in autumn unless its own `season_start` says otherwise.
For example, a winter start on `Master` alone leaves the first cave save in autumn.
After startup the game synchronizes seasons to the master.

| Shard | Preset | Task set | Map name | Roads |
| --- | --- | --- | --- | --- |
| `Master` | `SURVIVAL_TOGETHER` | `default` | Together | `default` |
| `Caves` | `DST_CAVE` | `cave_default` | Underground | `never` |

Both use `world_size=default`, the Large menu setting with a minimum side length of 425 tiles.
To generate a small roadless forest, explicitly set `world_size=small` and `roads=never` in its world overrides.
The same seed with different settings can change the terrain, roads and number of attempts.

```sh
dst-server map generate
dst-server map generate --seeds '{"Master":694927,"Caves":4827569}' --playable new-room
dst-server map generate --source cluster.json --maps views
dst-server map generate-surface 694927 --output forest.png --overlays '{"prefabs":["wormhole"]}'
dst-server map generate-cave 4827569 --output cave.svg
```

Pass `--source` a cluster JSON file, an archive or a directory containing a dedicated server configuration or client save.
Use the source's own shard directory names as seed keys, even if its advertised names differ.
An unknown shard is an error.
For a single map, supply one seed or leave it out.
The generator selects the one matching surface or cave in a static source and makes it the master of the new world.
Seed `0` is valid.
For every unspecified seed the Rust engine reverses the decimal Unix time in seconds and reads the first six digits.
It does this when generation begins for that shard, so two shards can get the same seed.
The dedicated server chooses its own missing seeds.
For a reproducible search, specify seeds explicitly.

```python
from dst_server import ClusterConfig, maps

config = ClusterConfig(max_players=12)
seeds = {"Master": 694927, "Caves": 4827569}
world = await maps.generate(source=config, seeds=seeds)
for name, shard in world.shards.items():
    origin = shard.map.origin
    print(name, shard.requested_seed, origin.seed, origin.build, origin.stage)

surface = await maps.generate_surface(694927)
cave = await maps.generate_cave(4827569)
png = await surface.map.render("png")
```

Python also accepts `source="Cluster_1"`, `source="cluster.json"` or an open [Save](rooms.md#open-a-save).
Use `generator = maps.Generator(source=config, seeds=seeds)` to reuse options across calls.
Calling `await generator.generate(seeds={})` overrides the stored seeds and lets each shard pick its own.

```rust
use dst_server::{
    ClusterConfig, Result,
    maps::{self, GenerateOptions, ImageFormat},
};

async fn forest_png(config: &ClusterConfig) -> Result<Vec<u8>> {
    let mut options = GenerateOptions::from_source(config);
    options.seeds = Some([("Master".into(), 694927), ("Caves".into(), 4827569)].into());
    let world = maps::generate_with(options).await?;
    world.shards["Master"].map.render(ImageFormat::Png)
}
```

Rust also offers `maps::generate()`, `maps::generate_surface(seed)` and `maps::generate_cave(seed)`.
Both single-map calls return a `GeneratedShard`.
An in-memory view includes the prefab groups selected with `fields`.
For one Rust-generated map, pass a 16-digit hexadecimal `session` to supply an ID independently of the seed.

The Rust engine supports stock survival forests and caves.
Both locations support all four sizes in the Linux game menu.
The generator and configuration reader also accept the literals `large` for size and `autumn` for the starting season.
Both literals are preserved in the save.
Forests and caves accept all four individual starting seasons and the game's three random season sets.
Each shard uses its own default, classic or highly random starting resources.
For caves, generation reads the first two entries of `background_node_range` as the stock bounds `{0, 1}`.
Additional safe integers remain in the shard index.
Forests also support stock roads and disabled roads.
Other settings must match the stock defaults for that location, including defaults explicitly written by the client.
Unsupported settings, dynamic Lua and active Mods fail without launching a game process.
Rust stops after the fifth failed attempt.
To compare a complete world with the game, match the build, shard roles, presets, effective settings and seeds.
Sample both engines at `at-generation` and compare every initial world and its companion `.meta` file.
The [parity check](native-parity.md) runs both engines and reports an unverified result if the matching server is absent.

## Generate with the Dedicated Server

Supply an installation root containing `bin64`, `data/databundles/scripts.zip` and `version.txt`.
Use only trusted local configuration, scripts and Mods.
A job stages its inputs in a private room, including configurations supplied in memory.
For dynamic Lua, provide the local source directory so the server can read the original scripts and resources.
For a multi-shard source with dynamic Lua, request the whole world.

```sh
dst-server map generate --source room-config --engine game --install /install \
  --seeds '{"Master":694927,"Caves":4827569}' --snapshots selected-worlds
```

```python
from dst_server import maps

game = maps.GameEngine(install="/install", stage="after_startup", timeout=900)
world = await maps.generate(source="room-config", engine=game)
```

Both engines sample the initial save at `at-generation` by default.
Only the game engine accepts `--stage after-startup` (`stage="after_startup"` in Python).
This stage waits for the shards to connect and selects a coordinated save after runtime Mods have loaded.
The default game job timeout is 900 seconds.
The job sets `pause_when_empty=false` in its private room so an empty world can save.
The published playable room restores the source setting, including an omitted key.
Fixed seeds are supplied before the game's first random draw.
Each shard reports the actual seed and game build in its map origin.
A Mod can change the requested seed.
Each shard's `attempts` records observed `GenerateNew` calls, finished attempts, retries, exhausted calls and restarts.
An attempt is finished when native generation reports failure or reaches world entity injection.
An unreadable log or a log without recognized messages yields `null`.
Builds 763928 and 765779 can restart generation after a call exhausts its five attempts.
If a running job fails or times out, `details.attempts_by_shard` records the counts observed through shutdown.
During generation, the worker uses loopback and free LAN ports in the game's range of 10998–11018, one per shard.
For fully offline generation, cache the Workshop Mods and use a worker with only loopback, such as Podman
with `--network=none`.
Use an executable temporary volume for the worker's per-shard game installations.

## Save the Results

By default the SDK returns the selected views in memory and the CLI prints a summary.
Use `--full` to include the selected map data in JSON.
The following options publish to separate new directories outside one another.

| CLI option | Python argument | Output |
| --- | --- | --- |
| `--maps` | `maps` | One `<shard>.cbor` per selected view. |
| `--snapshots` | `snapshots` | The selected world files and companion metadata, without an active session index. |
| `--playable` | `playable` | A stopped room that a dedicated server can open. |

Keep `view.origin` and read the file at `<shard>/save/session/<session>/<snapshot_id padded to 10 digits>`.
Reading a single file recovers the saved map, but the shard name and snapshot number belong to its path.
For a local client save slot, use the [client-compatible archive export](rooms.md#export-a-room).

When publishing a playable forest and cave pair, the Rust engine requires `[SHARD] name = Caves` in the secondary's `server.ini`.
Stock cave entrances match this name exactly, including case.
The game advertises the primary as `Master` even if its configured name differs or is omitted.
Map previews and snapshots still allow custom names.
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

## Generate Many Worlds

Use one JSON object of shard seeds per line in a regular file.
Each object must fit within 1 MiB and specify each shard at most once.

```sh
printf '%s\n' '{"Master":694927,"Caves":4827569}' '{"Master":0,"Caves":12346}' > seeds.jsonl
dst-server map generate-many seeds.jsonl --concurrency 4 --maps worlds
dst-server map generate-many seeds.jsonl --source room-config --engine game --install /install --concurrency 2
```

The `generate-many` command supports only `--maps` for file output.
It emits `[index, result]` as JSON Lines in completion order.
Each successful room gets a directory named after its zero-based input index.
An existing index directory is preserved and reported as an error for that input.
The CLI continues with the remaining inputs and exits with an error if any failed.

```python
from dst_server import maps


async def dimensions(seeds):
    inputs = (maps.GenerateOptions(seeds={"Master": seed}) for seed in seeds)
    async with maps.generate_many(inputs, concurrency=2) as batch:
        async for index, result in batch:
            if isinstance(result, Exception):
                raise result
            view = result.shards["Master"].map
            yield index, (view.width, view.height)
```

Use `maps.GenerateOptions.surface(seed)` or `maps.GenerateOptions.cave(seed)` for single-map inputs.
The batch yields `(input_index, result_or_exception)` in completion order.
Its concurrency limit defaults to one and counts rooms in progress and completed rooms waiting for delivery.
Each request for another result pulls synchronous inputs on the calling thread until the available slots are full.
Keep the iterator nonblocking so it can run on the event loop.
Pass a fresh generator if it uses context variables.
On early exit, the batch closes a generator it started in the same context in which it read the inputs.
Other iterators remain the caller's responsibility.
An input exception ends the iterator and occupies one result slot with its original index and exception type.
Cancellation and process interrupts propagate to the caller.
On a host that also runs players' rooms, run the batch in a separate process with its own CPU quota.
In Rust, use `maps::generate_many(inputs)` or `maps::generate_many_with(inputs, concurrency)`.
When stopping early in Rust, call `batch.close().await?` to wait for workers and propagate cleanup errors.
Cancelling a pending `anext(batch)` keeps its undelivered result available to the next reader.
Leaving the async context or calling `await batch.aclose()` waits for server shutdown and pending snapshot writes.
Cleanup can extend past the timeout.
Cancelling a Python generation call or closing its batch stops admission and waits for active workers.
Each output directory is published separately.
Cancellation leaves any directories already published in place.

## Working with Rust Records

The standalone `dst_worldgen::vanilla` module also exposes individual generation steps.
Call `surface_world(seed, session, &options)?` or `cave_world(seed, session, &options)?`.
Both return the successful attempt number and a `VanillaWorld`.
Call `world.to_bytes()?` before consuming the world with `world.into_map(&fields)?` if you need both outputs.
To edit individual records, keep the bytes alive and use `GeneratedWorld::from_bytes(&bytes)?`.
Serialize the edited records with `to_bytes` and read selected layers with `decode_world`.

## Inspecting Generation

Use `maps.seeds` in Python or `maps::seeds` in Rust to filter seeds before generating complete worlds.
Task selection stays the same across retries.
A preview shows the first attempt, which can fail or have different dimensions from the configured world.
Use a successful generation for final positions, distances and entity counts.

| Command | Result |
| --- | --- |
| `map seeds choose-tasks SEED` | Starting resource variants and ordered tasks. |
| `map seeds choose-layouts SEED` | The set pieces assigned to each task. |
| `map seeds surface-story SEED` | Mainland and lunar room graphs and their layout assignments for the default surface. |
| `map seeds cave-story SEED` | Room graphs and layout assignments on the first attempt of the default cave. |
| `map seeds search FILE` | Matching seeds from a file with one seed per line. |
| `map seeds surface-roads SEED` | The first road network on the default surface, with control points in tile coordinates. |
| `map seeds surface-sites SEED` | The two bridges to the lunar island and site coordinates after spring layout. |
| `map seeds preview SEED` | Terrain and selected entities on the first surface attempt. Add `--cave` for caves. |

Use `--task-set cave_default` for cave tasks.
The search accepts `--require-task` and `--require-layout` to narrow the selection.
It prints one JSON line per match or error, with the zero-based input index and either a seed or an error object.
The Rust functions `surface_world_checked` and `cave_world_checked` expose the selected tasks and set pieces
at `GenerationCheckpoint::Level`.
Returning an error there drops the seed before its first story graph.
Continuing uses the same selection and RNG state for normal generation.

In Python, call `maps.seeds.choose_tasks` or `maps.seeds.choose_layouts` for a single seed.
Use `await maps.seeds.surface_story(seed)` for the first graph and `await maps.seeds.surface_sites(seed)` for coordinates.
These coordinates describe the graph before the game centers it in the tile grid.
Use `maps.seeds.search` to scan a sequence of seeds.
For example, these surface conditions match seeds 4 and 7 among the candidates below.

```python
from dst_server import maps

async with maps.seeds.search(
    range(3, 32),
    required_tasks=["Frogs and bugs"],
    required_layouts=["Maxwell6"],
    concurrency=2,
) as matches:
    async for index, seed in matches:
        if isinstance(seed, Exception):
            raise seed
        print(index, seed)
```

For a terrain preview, choose the native stage at which to stop.

```sh
dst-server map seeds preview 12346 --stage connected --output land.png
dst-server map seeds preview 81731 --stage ground --output entrances.svg \
  --overlays '{"prefabs":["cave_entrance"]}'
dst-server map seeds preview 12346 --stage populated --output rabbits.png \
  --overlays '{"prefabs":["rabbithole"]}'
dst-server map seeds preview 12346 --stage ocean --output sea.svg \
  --overlays '{"prefabs":["monkeyisland_center","boat_cannon"]}'
```

`await maps.seeds.preview(seed)` returns a `MapView` that can be rendered, compared or patched in memory.
Use `maps.seeds.preview_many(seeds, concurrency=2)` for first-attempt surface previews in completion order.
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
If a required prefab is missing, the game can retry using the same seed and the next values in its random stream.
For the initial world after any retries, use `map generate` or `maps.generate`.
The native reference cases include forest and cave worlds, a retry and a seed reserved for independent comparison.

In caves, `ground` includes the cellular automata, both maze types and ordinary static layouts.
The `populated` stage then adds the cave rooms' other entities.

```sh
dst-server map seeds preview 318735 --cave --stage populated --output cave.png --overlays '{"prefabs":["pandoraschest"]}'
```

`dst_worldgen::vanilla::world_state::initial_world_network` builds the opening season and winter snow record.
A set of starting seasons takes one draw from the generation attempt after the map is encoded.
`generation_metadata` accepts the host's session identifier when available.
`add_world_entities` supplies the two pocket dimension containers after generation succeeds.

The [terrain benchmarks](../crates/dst-worldgen/tests/fixtures/README.md#rust-terrain-throughput)
compare throughput and memory use for a fixed range of seeds.

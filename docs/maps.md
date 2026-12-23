# Maps & World Generation

English · [简体中文](maps.zh-Hans.md)

Use `dst-server map` or `dst_server.maps` to read, render, generate and search worlds.
Run Python snippets inside an async function or `python -m asyncio`.

## Reading, Layers & Formats

For a room or archive, pass the exact shard directory name, such as `Master`.
The reader skips incomplete snapshots to find the latest complete one.
Use `--snapshot` to require an exact number, with no fallback.
You can also read a standalone world file, a `.cbor` map view or an SVG with an embedded map.
On a running room, `dst-server map refresh` requests one coordinated save and reads all shards.

```sh
dst-server map render room-299.7z --shard Master --output forest.webp \
    --layers default,bosses --exclude roads --prefabs reeds --scale 2
```

- The CLI selects the image format from the output extension (`.png`, `.webp`, or `.svg`).
  In Python, `await view.render()` defaults to PNG.
  Use `await view.render("webp", scale=2)` for lossless WebP or `await view.render("svg")` for SVG.
  PNG and WebP support `scale` and produce identical pixels with the same settings.
  WebP allows up to 16,384 pixels per side.
- Use `patch=` or `--patch @patch.json` to preview a rectangle in tile coordinates.
  For example, `{"x":0,"y":0,"width":1,"height":1,"tiles":["GRASS"]}` changes the bottom-left tile in the preview.
  The original map and the data embedded in SVG stay unchanged.
- The CLI writes images with `map render` and exports CBOR with `map read --output world.cbor`.
  Add `--overwrite` to replace an existing file.
- All three formats combine `layers` and explicit `prefabs` by union, then subtract `exclude`.
  Omit `layers` for `default` or pass `[]` (`--layers terrain`) for terrain only.
  Preset groups are `default`, `navigation` and `ocean`.
  In Python pass a list or tuple such as `prefabs=["reeds"]`, even for one prefab.
- A `MapView` keeps terrain, roads and built-in markers by default.
  Use `fields=` when reading or generating to select grids, topology, adjacency or custom prefabs.
  World `+x` points right and `+z` points up.
  At `scale=1` each world unit is one pixel, with a limit of 67,108,864 pixels per bitmap.
- `view.entities("wormhole")` returns an empty list when the map has no wormholes.
  Like `count`, it raises an error if the view lacks the requested data.
- Store the view in `.cbor` or embed it in SVG with `--embed-map` or `await view.render("svg", embed_map=True)`.
  Recover the view with `maps.read` or `maps.decode`.
  Read the origin of any rendered image with `dst-server map image-origin` or `maps.read_image_origin`.
  WebP stores this information in XMP metadata, limited to 1 MiB.

## Generation Engines

The default Rust engine targets PC build `768999` with `Master` and `Caves` shards of 425×425 tiles.
It needs no game installation or token.

```sh
dst-server map generate --seeds '{"Master":694927,"Caves":4827569}' --playable new-room
dst-server map generate-surface 694927 --output forest.png
```

```python
from dst_server import ClusterConfig, maps

world = await maps.generate(
    source=ClusterConfig(), seeds={"Master": 694927, "Caves": 4827569}
)
png = await world.shards["Master"].map.render()
```

- Key `seeds` by shard directory name.
  `0` is an explicit seed, and omitted seeds follow the game's clock rule.
- Rust supports all four survival world sizes, single and random starting seasons and starting resource varieties.
  Forest roads support `default` and `never`.
  Unsupported overrides, dynamic Lua and active Mods raise errors.
- Use `--engine game` for Mods, dynamic Lua or `--stage after-startup` to wait for shard connections and Mod setup.
  Pass `--install /install` or `maps.GameEngine(install="/install", stage="after_startup")`.
  The installation needs `bin64`, `data/databundles/scripts.zip` and `version.txt`.
  Outside the game image, the host must also provide the dedicated server's runtime libraries, including `libcurl-gnutls.so.4`.
  Run only trusted scripts and Mods.
  Offline jobs need cached Workshop Mods and free loopback ports in `10998`–`11018`.

### Regenerating a Running Room

Regeneration deletes the current world on each affected shard.
At deployment, rebuild the script bundle from the native `scripts.zip` with the same SDK and restart the game once.
Then choose either operation on a connected Agent client.

```python
# Replace the whole room only when every shard is empty
await client.regenerate(seeds={"Master": 12346, "Caves": 12347}, require_empty=True)

# Replace only the caves, preserving their settings by default
await client.regenerate_shard(shard="Caves", seed=12347)
```

Seeds range from `0` to `4294967295` and apply to one regeneration.
Whole-room regeneration also replaces omitted shards, which choose seeds in-game.
Check `(await client.get_runtime(shard="Master")).seeded_regeneration` for support on each target shard.
The Agent checks the new sessions and requested seeds.
For matching vanilla builds and supported settings, a failed trial generation stops the reset before deletion.
Custom scripts and Mods can prevent this check. Test the seed separately and back up the save before regenerating.
Reproducing a map also requires the same build, shard roles, world settings and Mods.

### Output Directories

Use new, non-overlapping directories for `--maps` (CBOR), `--snapshots` (raw saves and metadata) or `--playable`.
A playable room starts offline with LAN access only and an empty token.
To host online, add a token and turn off `offline_cluster` and `lan_only_cluster`.
You can also restore into an existing online room with `dst-server archive restore ... --level runtime`.
For linked cave entrances, set `name = Caves` in `[SHARD]` of the secondary shard's `server.ini`.
`map generate-many` and `maps.generate_many` default to serial generation.
Set `concurrency` to run jobs in parallel and receive indexed results in completion order.

## Searching Seeds & Generated Maps

Searches default to the available CPU parallelism per batch.
This applies to `maps.seeds.search`, `maps.search`, `maps.select` and the CLI's `map seeds search`.
Set `concurrency` (`--concurrency` in the CLI) to cap the number of seeds in flight.
Use 1 to search serially in input order.
Callbacks for different seeds can overlap, so avoid mutating shared state.

`maps.seeds.search` checks tasks, starting resource varieties and `assigned_layouts` before generating terrain.
`maps.seeds.preview` and `preview_many` show only the first attempt.
`maps.search` and `maps.select` check `placed_layouts` on the successful attempt after retries.
Repeating a name in either layout filter sets a minimum count.
Use `location="cave"` for caves and `source=` to inherit shard overrides.

- To keep the original map, pass `accept=lambda view: view.count("walrus_camp") >= 4` to `maps.search`.
  Use `async with` for early exit.
- To return custom results, use `maps.select` to process each `GeneratedShard` synchronously in its generation worker.
  Return `None` to skip a hit.
  Exceptions indicate failures.
  Rust generation records starting varieties in `swaps` and ground layouts in `placements`.
  Each placement has a room, lower left reservation tile and world coordinates of the layout center.
  The dedicated server omits both records.

Pick two maps where **one tile** is within 24 to 300 walking units of both the Pig King and the Bee Queen.
Among eligible tiles, give the walk to the Pig King twice the weight.

```python
from dst_server import maps


def base(shard: maps.GeneratedShard) -> maps.LocationScore | None:
    view = shard.map
    land = view.land()
    links = view.passages("wormhole")
    pig = view.points("pigking").walking(land, links=links)
    hive = view.points("beequeenhive").walking(land, links=links)
    candidates = land & pig.within(300, minimum=24) & hive.within(300, minimum=24)
    return candidates.best([pig, hive], weights=[2, 1])


batch = maps.select([35, 129, 385, 973], base)
for index, hit in await batch.best(2, key=lambda hit: hit.total):
    print(index, hit.point, hit.distances, hit.total)
```

Iteration yields input indices and results or exceptions in completion order.
`best` consumes the batch, keeping only the requested number of lowest scores and breaking ties by input order.
It skips `maps.GenerationExhaustedError` when all native generation attempts fail and propagates other errors.
Run expensive spatial calculations in `select` so that the `key` passed to `best` only reads the score.

## Positions, Regions & Distances

- A world position is an `(x, z)` pair with four units per tile.
  `maps.distance`, `nearest`, `near` and `count_within` use exact straight-line distances.
  `entities` queries an exact prefab, while `sites` combines states of a landmark.
  When limiting fields, include the whole layer (e.g. `{"layers": ["bosses"]}` for both hive states).
- `points` projects named sites or positions onto tiles.
  `land`, `ocean`, `terrain` and the road centerlines from `road_region` also return a `Region`.
  Combine regions on one map with `&`, `|` and `-`, or query boundaries, components and the largest square.
  `region.area` counts tiles, while `view.count("reeds", within=region)` counts individual plants.
- With `fields={"grids": ["nodeidtilemap"], "topology": True}`, filter `rooms()` by task or tag and pass room IDs to `room_region`.
  Use `room_at(point)` to look up the owner.
- `distances()` measures straight-line distance to the nearest target tile center.
  `walking(through)` uses four neighbors in the given region.
  Explicit reciprocal links add no walking distance.
  `at(point)` returns `None` for unreachable or empty targets.
  Both bounds of `within` are inclusive.
  Terrain connectivity and square sizes ignore entity collisions and building restrictions.
- `passages` returns reciprocal pairs once each.
  Between shards, pass native shard IDs and portal records from `saves.query_entities` with `include_data=True` to `maps.migrations`.
  The query raises an error if a new world has portals but no bindings yet.
  A saved directional binding cannot establish whether a portal is currently open.

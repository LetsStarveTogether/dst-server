# Configure a Room, Manage Players and Restore Saves

The examples use room 299 under `/srv/dst`.
Run Python snippets containing `await` inside an async function or in `python -m asyncio`.
For service installation, opening hours and recovery, see the [deployment guide](deployment.md).

## Configure a New Room

`Catalog()` includes only [native presets](../crates/dst-server/resources/settings/presets.json).
It has no templates or room assignments.
The [quick start](../README.md#open-a-room) uses `FOREST_CAVES` for a survival room.
This preset leaves the Steam group unset and the deployment environment empty.
For endless play with the same two shards, combine presets before building the cluster.

```python
from pathlib import Path

from dst_server.settings import Catalog, Room, compose

token = Path("/run/secrets/dst_cluster_token").read_text().strip()
catalog = Catalog()
endless = compose([catalog.preset("FOREST_CAVES"), catalog.preset("ENDLESS")])
cluster = endless.build(token=token, settings={"cluster_name": "Endless 299"})
room = Room(number=299, cluster=cluster)
```

The game supplies world settings omitted from a preset.
`room.dump()` masks credentials, while native files returned by `room.cluster.files()` contain their actual values.

### Use an LST Template and Enable a Mod

`Catalog.lst()` selects the bundled [LST community catalog](../crates/dst-server/resources/settings/lst.json).
Its templates include the community's room name, description and Steam group ID.
In `dst_server.settings`, `preset()` and `preset_names()` read the native presets.
The module-level `build_template()` and `fleet_room()` functions default to LST.
The same default applies to `dst-server template list`, `dst-server template build` and `dst-server host fleet`.

`build_template()` builds a cluster for any valid room number.
`fleet_room()` requires an assigned number and also applies the catalog's policy and deployment settings.
For LST, these include environment variables that configure telemetry.
This example selects the LST endless template and enables one Workshop Mod on both shards.

```python
from dst_server.settings import Catalog, Room

cluster = Catalog.lst().build_template("pure_endless", number=299, token=token)
room = Room(number=299, template="pure_endless", cluster=cluster)
mods = {"entries": {"workshop-2189004162": {"enabled": True}}}
room = room.edit_many([
    (f"/cluster/shards/{shard}/mods", mods) for shard in cluster.dump()["shards"]
])
print(room.public_info()["workshop_ids"])
```

### Build Your Own Catalog

`Catalog(definition)` extends the native presets with your own templates and room assignments.
Catalogs describe planned rooms.
Use `await host.list()` to discover managed services.

Save the following definition as `rooms.json`.

```json
{
  "name_prefix": "Example-",
  "policy": {"timezone": "Europe/Paris"},
  "templates": [
    {"name": "demo", "parts": ["FOREST_CAVES"], "rooms": [[7, 9]]}
  ],
  "schedules": [
    {
      "rooms": [[7, 7]],
      "label": "night",
      "window": {"start": "22:45", "end": "06:10"}
    }
  ]
}
```

```python
import json
from pathlib import Path

from dst_server import Host
from dst_server.settings import Catalog

host = Host("/srv/dst", "/etc/containers/systemd")
catalog = Catalog(json.loads(Path("rooms.json").read_text()))
room = catalog.fleet_room(7, token=token)
print(catalog.room_schedule(7))
await host.create(room)
print(await host.public_info(7, "play.example.org"))
```

Use `dst-server template list --catalog rooms.json` to list your templates.
Pass `--catalog rooms.json` to each `template build` and `host fleet` invocation to use your catalog in place of LST.
Rust callers can use `rooms::Catalog::from_value`.
`RoomPreset::build` and `Catalog::build_template` accept `Option<settings::types::ClusterSettings>`.
Templates compose the optional `base`, named parts in order, then the template's inline `preset`.
Define reusable pieces under `parts` or keep template-only pieces in `shared`.
Each inclusive range assigns slots from 0 through 299.
Use `overrides` for a slot label or image and `idle_regeneration` for selected ranges.
Each named window in `schedules` accepts an optional literal `name_suffix`.
Use either a shared policy schedule or named windows.
The same exclusivity applies to fleet-wide and per-range idle regeneration.
The optional `deployment` provides shared Quadlet settings.
Host allocates ports unless the catalog supplies mappings or a `port_plan` with a base and stride.
The first game/query pair starts at `base + number * stride` for the master.
Other shards follow in directory order.

`room.public_info()` and the Host operation `public_info` return a public subset of the configuration.
Python exposes the field types as `RoomInfo` and `ShardInfo` in `dst_server.settings`.
It includes gameplay settings, enabled Workshop IDs, policy and mapped game ports.
Only an explicit advertised address and a mapped port produce a join command.
Use the deployed room for actual port assignments and query status separately for availability.
Keep full configurations private, including arbitrary deployment environment variables and Mod parameters.

### Manage Workshop Items

The shared Mod download list includes Workshop items enabled on any shard or through `ForceEnableMod`.
Use `items` and `collections` under `/cluster/downloads` for extra Workshop IDs.
Omitting `downloads` when editing preserves the existing list of extras, and `downloads={}` clears those extras.
An ID that is both enabled and listed as an extra reads back as enabled.
For dynamic Mod scripts, edit the native files or replace the setup with both `downloads` and `mod_settings`.
The Agent checks loaded versions against Workshop every five minutes when automatic maintenance is enabled.
`status.agent.mod_check` reports the versions loaded by each shard, update targets and errors.
To announce a shutdown, update Mods and reopen during opening hours, run
`dst-server call update_mods '{"restart":true}' --socket /srv/dst/299/.dst-agent.sock`.
Use `DST_SERVER_MOD_PROXY` to route version checks and native downloads through an HTTP(S) proxy.

## Edit an Existing Room

Use `Host.edit_fields()` or `host edit` to change named fields on a managed room.
Host verifies that the service mounts the selected room before it changes configuration or permissions.
Use `RoomStore` to edit a standalone native directory.
Bulk Host commands select every Quadlet with the ownership marker.
Each selected room gets a result, including rooms whose service configuration needs repair.
If Host cannot read a candidate's ownership marker, it reports the path before submitting the batch.
Policy edits can run while players are connected.
Stop the games before changing cluster settings.
Stop the whole service to change deployment, published ports, shard names or the template.
With the service running, field edits are limited to `/cluster` and `/policy`.
Use player commands to update the admin, allow and block lists.
In Python, supply `ForestOverrides` at a path like `/cluster/shards/forest/world/overrides`.
For `/cluster/shards/forest/world/overrides/values`, use a mapping because the path omits the world kind.

```sh
dst-server host edit --room 299 --set '/cluster/settings/max_players=9'
```

`host status` reads an offline room without creating or acquiring its lock.
`RoomStore.load()`, `load_configuration()` and offline permission queries use the same read access.
A query that spans several files can see a concurrent edit between reads.
Stop the Agent and game processes before editing files directly.
`RoomStore.save()` and `RoomStore.save_policy()` take the exclusive room lock.

```python
from dst_server.settings import RoomStore

store = RoomStore("/srv/dst", quadlet_dir="/etc/containers/systemd")
room = store.load(299)
store.save(room.edit("/cluster/settings/cluster_description", "Friday games"))
```

Each shard directory with a `server.ini` participates in the room, with exactly one master.
The game uses the room as its persistent storage root.
It moves retired sessions into `trash/` and stores agreement data in `Agreements/`.
The game can delete retired sessions from `trash/` at startup when their timestamps are about seven days old.
Room exports omit `trash/`.
Filesystem snapshots of the whole room retain its contents for the lifetime of each snapshot.
It may also write the Mod ban list to `banned_mods.txt` in the room directory.
Using any of these names for a shard stops room startup with a configuration error.
Use Host to update the managed Quadlet when changing port mappings or deployment settings.
Changing a shard's internal game or query port offline through Host preserves its host port unless you supply a new mapping.
Keep the room lock file and any existing `.dst-server.json` across service replacements.
If an older root query created the lock, stop the service and set the existing file's owner to the service user.

### Room Management State

The SDK creates `.dst-server.json` only when the room has information to keep and removes it when the last entry clears.
A room with a template and automatic Mod updates disabled stores just these settings during normal operation.

```json
{"template":"pure_endless","policy":{"mod_auto_update":false}}
```

By default, rooms open all day in local time, update Mods automatically and keep idle worlds.
Use `read_configuration` or `status` to see the effective policy.
The Agent compacts older files on startup.
It keeps pending or failed Mod work in `policy_state.mods`.
With idle regeneration enabled, `policy_state.closed_activity` carries verified activity across clean shutdowns.
The `recovery` section protects world and player progress and records when the automatic rollback has been used.
Back up this file with the room.

Each launch rewrites the shard's `dst_server_driver.json` with a nonce, telemetry profile and any control request.

## Find a Player and Manage Access

Connect to the room socket to query players across shards and change account permissions.
Use the player's Klei `userid` from `list_players` for subsequent calls.

```python
from dst_server import Client

async with await Client.connect("/srv/dst/299/.dst-agent.sock") as client:
    print(await client.call("list_players"))
    print(await client.read_permissions())
    await client.whitelist("KU_example")
```

`get_player` returns the player's location and character details, including a loading state during character selection.
`client.ban(userid, seconds=600)` sets a temporary ban and `client.ban(userid)` sets a permanent one.
`read_permissions()` reads the permanent lists, and native temporary bans expire on their own.
`Host` takes the room number first and can edit permanent permission lists while the service is stopped.

In Python, `await host.announce(299, "Welcome", count=2)` sends two messages one second apart by default.
The generic `announce` request defaults to 30 seconds, so specify `interval` for the same timing in a batch or on the CLI.
Replace the former `"operation":"announce"` in saved batches with a `call` carrying the `announce` request.

```sh
dst-server host run --room 299 '{"operation":"call","request":{"method":"announce","arguments":{"message":"Welcome","count":2,"interval":1}}}'
```

Use `await client.list_vote_commands()` to discover the game's registered votes.
Pass the starter's `userid` and any required target to `client.start_vote()`.
Read `client.get_vote()` to follow the vote.
`dst-server describe` and `dst-server describe --shard` list the available calls and their arguments.
After a caller timeout on a mutation, check `status.operations.current` and `status.operations.last` before retrying.

## Export a Room

Export packs world and player saves, native settings, Mod configuration and supported Mod progress into a 7z archive.
Export reads custom settings (`.wsp`) and generation (`.wgp`) files from each shard's `save/world_presets`.
It includes only the presets referenced by an enabled `worldgenoverride.lua`.
Import and export fail if a referenced custom preset is missing or malformed.
Use a new output filename.
The CLI writes a temporary file in the destination directory and publishes the archive only after compression succeeds.

```sh
dst-server archive export 299 --output room-299.7z
```

Export can read a running room directly.
For a consistent backup, stop the games cleanly first so every shard finishes its final save.
Ordinary exports check that the latest numbered world in each indexed session exists and is nonempty.
This lets you keep a copy even when the SDK cannot decode the world.
For full recovery, also back up credentials, permission lists, local Mods and downloads, Agent state and the Quadlet.
Each shared archive gets a fresh cluster key.
When overriding the export configuration of a saved world, keep its shard IDs and its Forge or Gorge game mode.

Use `--client-compatible` to package exactly one master and one secondary as a game client save slot.
Start the master at least once or generate a playable room first.
The client treats a slot without a master session as empty.
The exporter checks the latest world for every indexed session before creating the slot.
The exporter fills missing search fields in the master index from the room name and description.
This also works before a dedicated server has opened a Rust-generated room.
In Python, `async with export_cluster(store, 299) as archive:` from `dst_server.archive` gives access to the seekable `archive.stream`.
Call `await archive.save(path)` to save locally or `await archive.upload()` with your S3 or R2 environment.
Cancelling an upload waits for the current request and any multipart cleanup to finish.
If S3 confirms completion during cancellation, the Python cancellation exception includes the object key.
If the connection fails during completion, check the bucket before retrying.
In Rust, call `task.request_cancel()` and then `task.finish().await?`.
A clean cancellation returns `None` and a completed upload returns `Some(receipt)`.

## Inspect or Restore an Archive

`dst-server archive import room-299.7z` inspects the selected files and configuration in memory.
Both room imports and map reads limit the archive to 100,000 entries.
The archive on disk and its total decompressed contents must each fit within 2 GiB.
The 7z preflight check separately limits header buffers and header decoder dictionaries to 128 MiB each.
These limits do not bound total process memory.
Use `--output` to write a new room directory at a path that does not exist.
Supply the new server's own token before hosting online.

```sh
dst-server archive import room-299.7z --output restored-299
```

To restore an existing room, back up the destination, stop its Agent and all game processes, and run from outside its directory.
The apply operation replaces the selected saves in full, including player data.
Every `--into` level clears `agent_run`, `recovery` and `policy_state` from `.dst-server.json`.
This discards pending rollbacks, idle timers and queued Mod maintenance while keeping the room's policy configuration.

```sh
dst-server archive import room-299.7z --into /srv/dst/299 --level data
```

| Level | Content replaced |
| --- | --- |
| `data` | World and player saves, snapshots, indexes and saved game progress. |
| `runtime` (default) | All of `data`, plus Mod settings, download lists, world overrides and referenced presets. Selected override files absent from the archive are removed. |
| `all` | All of `runtime`, plus `cluster.ini` and each `server.ini`, including network settings and ports. Check the Quadlet's published ports before restarting. |

When importing a [generated room](maps.md#vanilla-generation-in-rust), use `runtime` to keep the destination's network settings.
With `all`, the room inherits the generated configuration's offline and LAN restrictions.

Applying requires matching shard counts and a complete indexed world snapshot in each source shard.
Both apply and client export check the native save structure, terrain, entity table and original session ID.
They reject an unreadable latest snapshot even when an earlier one can be read.
For inspection or recovery, `--output` can extract the files to a new directory without decoding the worlds.
All three levels keep local preset files.
At `runtime` and `all`, a name collision with a different local preset stops the import before the room is replaced.
When a dedicated server archive sets `shard_enabled = true`, each shard's `server.ini` must declare `is_master`.
Local import and export require every shard in a fixed rollback plan to have its nonempty target snapshot.
A retired shard with a recorded load failure must retain that world at the recorded snapshot or a newer one.
At `data` and `runtime`, the destination keeps its shard settings and must match explicit source shard IDs.
When a source omits a secondary shard ID, the importer uses its directory name or its unique role.
Before applying that archive to a room with custom IDs, confirm the original assignment or restore to a new directory.
To transfer a world between Forge, Gorge and ordinary rooms, use `all` so the game mode travels with the save.
Ambiguous matches fail before publication.
The destination keeps its token and permission lists.
The importer stages the room next to the destination and exchanges both directories.
The parent must be writable and on the same filesystem.
In Python, `await import_cluster(path)` from `dst_server.archive` exposes the parsed `configuration` and `files`.
Explicit INI settings take precedence over values inherited from the master shard index.
Import checks related fields such as `whitelist_slots` and `max_players` after merging these values.
Use `await imported.save(new_path)` or `await imported.apply(existing_path, level="data")` on the returned object.

## Query Klei or Steam

```python
from dst_server import KleiClient

klei = KleiClient()
print(await klei.get_latest_build("release"))
print(await klei.lobby("us-east-1"))
```

`get_latest_build()` returns the largest numeric build in the branch and reports an error if the branch has none.
Use `await KleiClient(access_token=token).room(row_id, region)` for lobby details and player data.
In Rust, pass up to 100 `PublishedFileId` values to `dst_server::steam::Client::published_file_details`
and inspect each result. [Workshop client](../crates/dst-server/src/steam.rs)

`get_version_summary("release")` returns separate outcomes for the branch build and the first page of announcements.
The page records the largest release and test numbers and every row marked current by the publisher.
Either source can fail independently.

```python
from dst_server import KleiClient, LobbyFilter, RoomFilter
from dst_server.external import parse_room_progress

klei = KleiClient(access_token=token)
lobby = LobbyFilter(name_contains="Endless", min_players=1, min_free_slots=1)
result = await klei.search_rooms(
    RoomFilter(lobby=lobby, min_day=5), regions=["us-east-1"], platforms=["Steam"]
)
print(result["summary"])
for room in result["rooms"]:
    print(room["name"], parse_room_progress(room.get("data"), room.get("season")))
```

`search_lobbies(lobby)` needs no access token.
Choose `regions` and `platforms` to limit requests to specific Klei listings.
All supplied conditions must hold, including every requested tag and all player conditions on the same player.
Numeric bounds are inclusive. Lobby and player names use literal substring matching with Unicode simple case folding.
Room search screens listings before fetching details once per region and row ID, then checks the current values again.
Inspect `lobby_errors`, `room_errors`, `missing`, `unmatched`, `unknown_day` and `unknown_players` separately.
When the player list is shorter than the connected count, a missing player match is inconclusive.
Counts cover observed matches only, especially when `summary.incomplete` is true.
The Klei host field identifies a lobby owner independently of the machine that manages a room.

`parse_room_data` reads static Lua tables and field lists without executing scripts.
`parse_room_progress` distinguishes missing data, invalid values and valid progress.
Zero remaining days is valid and 10000 denotes a constant season.

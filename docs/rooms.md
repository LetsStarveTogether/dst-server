# Configure a Room, Manage Players and Restore Saves

The examples use room 299 under `/srv/dst`.
Run Python snippets containing `await` inside an async function or in `python -m asyncio`.
For service installation, opening hours and recovery, see the [deployment guide](deployment.md).

## Configure a New Room

A `ClusterConfig` holds game settings, shards, world overrides and Mod configuration.
Use it directly for [map generation](maps.md#vanilla-generation-in-rust) or to create a managed room.
A `RoomSpec` adds a deployment, policy and optional template.
Pass the room number when you call `create`.

```python
from pathlib import Path

from dst_server import ClusterConfig, LocalHost, RoomSpec
from dst_server.config import DailyWindow, Policy

token = Path("/run/secrets/dst_cluster_token").read_text().strip()
cluster = ClusterConfig(
    cluster_name="Forest 299", max_players=12, pvp=False, token=token
)
cluster.validate()
room = RoomSpec(
    cluster=cluster,
    policy=Policy(schedule=[DailyWindow(start="20:30", end="01:15")]),
)
host = LocalHost("/srv/dst", "/etc/containers/systemd")
await host.create(299, room)
```

The [quick start](../README.md#open-a-room) shows how to configure the volume mapping for root-owned files.
Fresh survival worlds use `Master` and `Caves`.
Both `create` and `replace_config` accept a `ClusterConfig`, a `Save`, a directory or a JSON file.
For example, `await host.create(299, "Cluster_1")` uses only the configuration.
Creation rejects references to separate custom world presets before writing any room files.
Use [restore](#inspect-or-restore-an-archive) to transfer progress and custom preset files.

Load a complete configuration with `ClusterConfig.from_dir("Cluster_1")` or `ClusterConfig.from_file("cluster.json")`.
A single INI or Lua file supplies only its own settings, for example `ClusterSettings.from_file("cluster.ini")`.
Static parsing never executes Lua.
Use the [local game engine](maps.md#generate-with-the-dedicated-server) for trusted dynamic scripts.
Use `resolve()` to inspect the effective configuration after inheritance.
The SDK checks syntax and field types on input and relationships such as `whitelist_slots <= max_players` after merging.

```python
from dst_server import ClusterConfig

files = cluster.to_files()
copy = ClusterConfig.from_files(files)
print(copy.to_dict())
```

`to_dict()` masks known credentials.
Python's `dataclasses.asdict()` exposes the underlying fields.
Rust's `DeploymentOptions` omits the environment from debug output and ordinary serialization.
Its `as_value()` method includes the environment for editing.
Keep native files returned by `to_files()` and JSON from `render()` private.
The CLI command `dst-server config files @cluster.json` also includes any credentials you supplied.
Keep its output out of logs.
For `cluster_token.txt`, a missing file (`token=None`) keeps the destination's token.
An empty file (`token=""`) clears it and a nonempty file replaces it.
Similarly, `mod_settings=None` leaves Mod settings unchanged and `ModSettings()` clears them.
Preserve that distinction when passing files between calls.

### Compose Native Presets

`Catalog()` includes only [native presets](../crates/dst-server/resources/settings/presets.json).
It has no templates or room assignments.
To create an endless game, compose the forest and caves preset with the endless settings.
Presets can specify their own shard names, so check `cluster.shards` before assigning seeds.

```python
from dst_server.config import ClusterSettings, RoomPreset
from dst_server.rooms import Catalog

catalog = Catalog()
endless = RoomPreset.compose([
    catalog.preset("FOREST_CAVES"),
    catalog.preset("ENDLESS"),
])
cluster = endless.build(
    token=token, settings=ClusterSettings(cluster_name="Endless 299")
)
```

### Use an LST Template and Enable a Mod

`Catalog.lst()` selects the bundled [LST community catalog](../crates/dst-server/resources/settings/lst.json).
Its templates include the community's room name, description and Steam group ID.
Use `--lst` for the LST catalog with `template list`, `template build` and `host fleet`.

`build_template()` builds a cluster for any valid room number.
`fleet_room()` requires an assigned number and also applies the catalog's policy and deployment settings.
For LST, these include environment variables that configure telemetry.
This example selects the LST endless template and enables one Workshop Mod on both shards.

```python
from dst_server import RoomSpec
from dst_server.config import ModOverride, ModOverrides
from dst_server.rooms import Catalog

cluster = Catalog.lst().build_template("pure_endless", number=299, token=token)
for shard in cluster.shards.values():
    shard.mods = ModOverrides(
        entries={"workshop-2189004162": ModOverride(enabled=True)}
    )
room = RoomSpec(template="pure_endless", cluster=cluster)
```

### Build Your Own Catalog

`Catalog(definition)` extends the native presets with your own templates and room assignments.
Catalogs describe planned rooms.
Use `await host.list_rooms()` to discover managed services.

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

from dst_server import LocalHost, RoomSpec
from dst_server.rooms import Catalog

host = LocalHost("/srv/dst", "/etc/containers/systemd")
catalog = Catalog(json.loads(Path("rooms.json").read_text()))
room = catalog.fleet_room(7, token=token)
await host.create(7, RoomSpec.from_room(room))
print(await host.get_public_info(7, address="play.example.org"))
```

Use `dst-server template list --catalog rooms.json` to list your templates.
Pass `--catalog rooms.json` to each `template build` and `host fleet` invocation to use that definition.
The command `dst-server template build demo --catalog rooms.json --number 7` selects the first slot in this example.
This catalog's `FOREST_CAVES` preset names the directories `forest` and `cave`.
The default number is 0 and omitting `--token-file` leaves the token unspecified.
In Rust, `rooms::Catalog::from_value` reads the same JSON definition.
Use `catalog.preset(name)?.build()?` to build a native preset or `catalog.build_template("demo")?` for a named template.
Both return an editable `ClusterConfig`.
Pass `rooms::TemplateOptions` to `build_template_with` to override the number, credentials or settings.
Templates compose the optional `base`, named parts in order, then the template's inline `preset`.
Define reusable pieces under `parts` or keep template-only pieces in `shared`.
Each inclusive range assigns slots from 0 through 299.
Use `overrides` for a slot label or image and `idle_regeneration` for selected ranges.
Each named window in `schedules` accepts an optional literal `name_suffix`.
Use either a shared policy schedule or named windows.
The same exclusivity applies to fleet-wide and per-range idle regeneration.
The optional `deployment` provides shared Quadlet settings.
The host allocates ports unless the catalog supplies mappings or a `port_plan` with a base and stride.
The first game/query pair starts at `base + number * stride` for the master.
Other shards follow in directory order.

`get_public_info` returns a `RoomInfo` with a public subset of the configuration.
It includes gameplay settings, enabled Workshop IDs, policy and mapped game ports.
Only an explicit advertised address and a mapped port produce a join command.
Use the deployed room for actual port assignments and query status separately for availability.
Keep full configurations private, including arbitrary deployment environment variables and Mod parameters.

### Manage Workshop Items

The shared Mod download list includes Workshop items enabled on any shard or through `ForceEnableMod`.
Use `items` and `collections` under `/cluster/downloads` for extra Workshop IDs.
Omitting `downloads` when editing preserves the existing list of extras.
Use `WorkshopDownloads()` in Python or `{}` in JSON to clear those extras.
An ID that is both enabled and listed as an extra reads back as enabled.
For dynamic Mod scripts, edit the native files or replace the setup with both `downloads` and `mod_settings`.
The Agent checks loaded versions against Workshop every five minutes when automatic maintenance is enabled.
`status.agent.mod_check` reports the versions loaded by each shard, update targets and errors.
To announce a shutdown, update Mods and reopen during opening hours, run
`dst-server call update_mods '{"restart":true}' --socket /srv/dst/299/.dst-agent.sock`.
Use `DST_SERVER_MOD_PROXY` to route version checks and native downloads through an HTTP(S) proxy.

## Edit an Existing Room

Use `LocalHost.patch_config` or `host edit` to change individual fields on a managed room.
Use `get_config` to read its `ClusterConfig` and `replace_config` to replace the configuration.
A patch keeps omitted settings, including dynamic Lua scripts unrelated to the edit.
The host verifies that the service mounts the selected room before it changes configuration or permissions.
Use `RoomStore` to edit a standalone native directory.
With `--all`, host commands select every Quadlet with the ownership marker.
Each selected room gets a result, including rooms whose service configuration needs repair.
If the host cannot read a candidate's ownership marker, it reports the path before submitting the batch.
Policy edits can run while players are connected.
Stop the games before changing cluster settings.
Stop the whole service to change deployment, published ports, shard names or the template.
With the service running, field edits are limited to `/cluster` and `/policy`.
Use player commands to update the admin, allow and block lists.

```python
from dst_server.config import ClusterSettings

await host.patch_config(299, ClusterSettings(max_players=9))
```

`patch_config` and `edit_fields` finish without reading the configuration back.
Call `await host.get_config(299)` when you need the updated values.

```sh
dst-server host edit 299 --set '/cluster/settings/max_players=9'
```

`host status` reads an offline room without creating or acquiring its lock.
Reading a room through `RoomStore` or querying offline permissions uses the same read access.
A query that spans several files can see a concurrent edit between reads.
Stop the Agent and game processes before editing files directly.
`RoomStore.save()` and `RoomStore.save_policy()` take the exclusive room lock.

Each shard directory with a `server.ini` participates in the room, with exactly one master.
The game uses the room as its persistent storage root.
It moves retired sessions into `trash/` and stores agreement data in `Agreements/`.
The game can delete retired sessions from `trash/` at startup when their timestamps are about seven days old.
Room exports omit `trash/`.
Filesystem snapshots of the whole room retain its contents for the lifetime of each snapshot.
It may also write the Mod ban list to `banned_mods.txt` in the room directory.
Using any of these names for a shard stops room startup with a configuration error.
Use `host edit` to update the managed Quadlet when changing port mappings or deployment settings.
Offline edits to a shard's internal game or query port keep its host port unless you supply a new mapping.
Keep the room lock file and any existing `.dst-server.json` across service replacements.
If an older root query created the lock, stop the service and set the existing file's owner to the service user.

### Room Management State

The SDK creates `.dst-server.json` only when the room has information to keep and removes it when the last entry clears.
A room with a template and automatic Mod updates disabled stores just these settings during normal operation.

```json
{"template":"pure_endless","policy":{"mod_auto_update":false}}
```

By default, rooms open all day in local time, update Mods automatically and keep idle worlds.
Use `get_policy` or `get_status` to see the effective policy.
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
from dst_server import AgentClient

async with await AgentClient.connect("/srv/dst/299/.dst-agent.sock") as client:
    print(await client.list_players())
    print(await client.get_permissions())
    await client.whitelist("KU_example")
```

Use `async with await host.connect(299) as client` if you already have a `LocalHost`.
`get_player` returns the player's location and character details, including a loading state during character selection.
`client.ban(userid, seconds=600)` sets a temporary ban and `client.ban(userid)` sets a permanent one.
`get_permissions()` reads the permanent lists, and native temporary bans expire on their own.
`LocalHost` takes the room number first and can edit permanent permission lists while the service is stopped.

`await host.announce(299, "Welcome", count=2)` sends two messages 30 seconds apart by default.
Supply `interval` in seconds to change the delay.

```sh
dst-server call announce '{"message":"Welcome","count":2,"interval":1}' --socket /srv/dst/299/.dst-agent.sock
```

Use the connected Agent client for `kick(userid)` and voting.
Use `await client.list_vote_commands()` to discover the game's registered votes.
Pass the starter's `userid` and any required target to `client.start_vote()`.
Read `client.get_vote()` to follow the vote.
`dst-server describe` and `dst-server describe --shard` list the available calls and their arguments.
After a caller timeout on a mutation, check `status.operations.current` and `status.operations.last` before retrying.

## Open a Save

Open a save directory to inspect its existing world.
Reading the configuration or a map leaves the player directories, path encoding, `savelocation`, keys and shard IDs intact.
The SDK can read one shard without loading every player file and snapshot.
On Linux dedicated server build `765779`, a fresh offline single-shard room used encoded player paths when
`encode_user_path` was omitted.

```python
from dst_server.saves import Save

save = await Save.open("Cluster_1")
config = save.config()
snapshots = save.list_snapshots("Master")
view = await save.read_map("Master")
if snapshots:
    first = await save.read_snapshot(snapshots[0])
```

Snapshot references identify the shard directory, session and snapshot number.
The list starts with the newest snapshot.
An implicit read can fall back while the game writes a new snapshot.
An explicit reference must match exactly.
A rollback can change what the same reference points to.
Use `await save.export_snapshots(selected, destination)` to retain the selected worlds and metadata.
Use [map generation](maps.md#vanilla-generation-in-rust) to start over from the settings in a save.
Use [archive import](#inspect-or-restore-an-archive) to convert an existing save for another room.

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
Shared archives omit sensitive credentials, permission lists, installed local Mods and Agent management state.
For full recovery, also back up credentials, permission lists, local Mods and downloads, Agent state and the Quadlet.
Each shared archive gets a fresh cluster key.
When overriding the export configuration of a saved world, keep its shard IDs and its Forge or Gorge game mode.

Use `--client-compatible` to package exactly one master and one secondary as a game client save slot.
Start the master at least once or generate a playable room first.
The client treats a slot without a master session as empty.
The exporter checks the latest world for every indexed session before creating the slot.
The exporter fills missing search fields in the master index from the room name and description.
This also works before a dedicated server has opened a Rust-generated room.

```python
from dst_server import archive
from dst_server.rooms import RoomStore

with await archive.export(RoomStore("/srv/dst"), 299) as pack:
    await pack.save("room-299.7z")
```

Read `pack.stream` for seekable access or use `await pack.upload()` with your S3 or R2 environment.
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
The restore takes the room lock and replaces the selected saves in full, including player data.
Every restore level clears `agent_run`, `recovery` and `policy_state` from `.dst-server.json`.
This discards pending rollbacks, idle timers and queued Mod maintenance while keeping the room's policy configuration.

```sh
dst-server archive restore room-299.7z /srv/dst/299 --level data
```

| Level | Content replaced |
| --- | --- |
| `data` | World and player saves, snapshots, indexes and saved game progress. |
| `runtime` (default) | All of `data`, plus Mod settings, download lists, world overrides and referenced presets. Selected override files absent from the archive are removed. |
| `all` | All of `runtime`, plus `cluster.ini` and each `server.ini`, including network settings and ports. Check the Quadlet's published ports before restarting. |

**Every level preserves the destination's token, permission lists, password and Steam group settings.**
Change or clear those access restrictions separately.
When restoring a [generated room](maps.md#vanilla-generation-in-rust), use `runtime` to keep the destination's network settings.
With `all`, the room inherits the generated configuration's offline and LAN restrictions.

A restore requires matching shard counts and a complete indexed world snapshot in each source shard.
Both restore and client export check the native save structure, terrain, entity table and original session ID.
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
The importer stages the room next to the destination and exchanges both directories.
The parent must be writable and on the same filesystem.

```python
from dst_server import archive

imported = await archive.import_cluster("room-299.7z")
config = imported.config()
print(config.to_dict())
await imported.save("restored-299")
```

Explicit INI settings take precedence over values inherited from the master shard index.
Import checks related fields such as `whitelist_slots` and `max_players` after merging these values.
To replace progress in an existing stopped room, use `await imported.restore(existing_path, level="data")`.
The direct call `await archive.restore(source, existing_path)` uses `runtime` by default.

## Query Klei or Steam

```python
from dst_server import KleiClient

klei = KleiClient()
print(await klei.get_latest_build(branch="release"))
rows = await klei.get_lobby("us-east-1", "Steam")
print(len(rows.rows), rows.invalid)
```

`get_latest_build()` returns the largest numeric build in the branch and reports an error if the branch has none.
`get_versions()` reads the announcement page, including dates followed by three periods.
`get_version_summary(branch="release")` returns separate outcomes for the branch build and the first page of announcements.
The page records the largest release and test numbers and every row marked current by the publisher.
Either source can fail independently.

Use a Klei access token for room details and player data.
Keep it separate from the cluster token used to host a game.
`get_room(row_id, region)` returns `None` when the room disappears.
You can omit the platform in `get_lobby(region)` when the client has one configured platform.

```python
from os import environ

from dst_server import KleiClient
from dst_server.klei import LobbyFilter, RoomFilter, parse_room_progress

klei = KleiClient(access_token=environ["KLEI_ACCESS_TOKEN"])
lobby = LobbyFilter(name_contains="Endless", min_players=1, min_free_slots=1)
result = await klei.search_rooms(
    filter=RoomFilter(lobby=lobby, min_day=5),
    regions=("us-east-1",),
    platforms=("Steam",),
)
print(result.summary.matched, result.summary.incomplete)
for room in result.rooms:
    print(room.name, parse_room_progress(room.data, room.season).day)
```

`search_lobbies(filter=lobby)` needs no access token.
Choose `regions` and `platforms` to limit requests to specific Klei listings.
Use `LobbyFilter(build=765779)` to match a specific game build.
All supplied conditions must hold, including every requested tag and all player conditions on the same player.
Numeric bounds are inclusive. Lobby and player names use literal substring matching with Unicode simple case folding.
Room search screens listings before fetching details once per region and row ID, then checks the current values again.
Inspect `lobby_errors`, `room_errors`, `missing`, `unmatched`, `unknown_day` and `unknown_players` separately.
When the player list is shorter than the connected count, a missing player match is inconclusive.
Counts cover observed matches only, especially when `summary.incomplete` is true.
The Klei host field identifies a lobby owner independently of the machine that manages a room.
With a `host` filter, both searches exclude other hosts' rows before counting `summary.invalid_lobbies`.
Malformed rows with a missing or unreadable host still count and set `summary.incomplete` to true.

Raw `get_lobby` counts every invalid record.
A failed request stays in the per-query errors even when every region fails.
In that case `summary.incomplete` is true and an empty match list gives no evidence that rooms are absent.

`parse_room_data` reads static Lua tables and field lists without executing scripts.
`parse_room_progress` distinguishes missing data, invalid values and valid progress.
Zero remaining days is valid and 10000 denotes a constant season.

Use `SteamClient` to query up to 100 Workshop items per call.

```python
from dst_server import SteamClient

files = await SteamClient().get_published_file_details([2189004162], timeout=30)
for file in files:
    if file.result.value is None:
        print(file.id, file.result_code, file.result.error)
    else:
        print(file.id, file.result.value.title)
```

Rust callers pass a slice of `dst_server::steam::PublishedFileId` values to `SteamClient::get_published_file_details`.
Each item keeps Steam's result code, even when every requested file is missing.
An identifiable item with a missing or malformed code returns a protocol error and `result_code=None`.
Check the item outcome as well, since Steam can return code `1` with invalid metadata.
Invalid arguments or a response with missing, extra or unidentifiable IDs fail the whole call.
In Python, inspect `DstError.code`, `message` and `details` when a call fails.

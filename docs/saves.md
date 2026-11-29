# Native Save Inspection

English · [简体中文](saves.zh-Hans.md)

Use `dst_server::saves`, Python's `dst_server.saves`, or `dst-server save` to inspect saves without running Lua or the game.
For backup and restore, see [Room Hosting](hosting.md#saves--archives).

## Choosing an Input

| Input | Python | CLI |
| --- | --- | --- |
| Room directory or archive | `inspect(path)`, `list_players(path)` | `save inspect`, `save players` |
| One shard in a room or archive | `inspect_world(path, shard="Master")`, `query_entities(path, shard="Master")` | `save inspect --shard Master`, `save entities --shard Master` |
| Standalone world snapshot | `inspect_world(path)`, `query_entities(path)` | `save inspect`, `save entities` |
| Standalone player snapshot | `parse_player(data)` with the file's bytes | `save players` |

Path functions recognize ZIP, 7z, single-volume RAR and TAR by content, even without a filename extension.
TAR may be uncompressed or compressed with gzip, bzip2, XZ or Zstandard.
Encrypted and split archives are unsupported.
For repeated reads, open a directory with `await saves.Save.open(path)` or use `Save.from_files(files)` for unpacked files.
Use the exact shard directory name.
`room.active_session("Master")` returns the active session ID or `None` if the shard index has no active session.
World reads select the latest complete snapshot in the active session, skipping writes in progress.
`latest_snapshot_id` is the highest file number, while `world.snapshot_id` identifies the snapshot actually read.
With `snapshot=15` or `--snapshot 15`, a missing, incomplete or invalid snapshot fails without fallback.
Omit shard and snapshot selectors for standalone files.

## Inspecting a Room

```python
import asyncio
from dst_server import saves


async def main() -> None:
    room = await saves.Save.open("/srv/dst/299")
    for shard, summary in (await room.inspect()).shards.items():
        world = summary.world
        day = world.clock.day if world and world.clock else None
        print(shard, summary.session, day, summary.player_count)

    result = await room.query_entities("Master", prefabs=["sapling"], limit=0)
    print(result.counts_by_prefab)


asyncio.run(main())
```

`inspect` includes the clock (day 1 starts at cycle 0), season, enabled Mods and entity counts.
`query_entities` accepts a list or tuple of prefab names, even for one name, or a `prefix`.
A single string such as `prefabs="sapling"` is invalid.
`limit` caps returned entities while counts cover all matches.
Use `limit=0` or `--counts-only` for counts alone and `include_data=True` for entity data.

`room.list_players()` reads the latest player snapshots across all shards.
Pass `shard="Master"` to select one shard.
Set `include_raw=True` to retain the parsed Lua table.
`age_days` measures elapsed game days and is `None` when only the displayed day number is available.
A zero-byte player file means `despawned`, as on reroll or shard migration.

`decode_klei` and `encode_klei` handle `plain`, `klei_1` and `klei_1d` (base64 + zlib) with size limits.
World reads unwrap these containers automatically.

```sh
dst-server save inspect room-299.7z --shard Master --snapshot 15
dst-server save entities /srv/dst/299 --shard Master --prefab sapling --counts-only
dst-server save decode /srv/dst/299/Master/save/modindex
```

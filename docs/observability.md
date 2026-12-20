# Observability & Gameplay History

English · [简体中文](observability.zh-Hans.md)

The Agent records player activity locally and publishes gameplay events over its socket, journal and optional OTLP.
The same event carries the same `uid` (`log.record.uid`) across all three channels.
Run the Python examples inside an async function or `python -m asyncio`.

## Player Statistics and Recording

Each Agent stores player statistics in a local Turso database, `.dst.turso`, in the room directory.
The local Host runs read-only queries.
Turso needs write access to the database and its directory to manage the `-wal` and `-tshm` files.
Each Klei account has the same `survivor_id` across rooms, taken from the game event's `userid`.
For events with two participants, `related_survivor_id` identifies the other participant.
For example, a revival records the revived Survivor first and the rescuer second.
The database excludes names, Steam accounts, chat, tokens and QQ bindings.
Hosts can read stopped rooms without starting the game or querying Netdata.

| Environment | Agent option | Default | Output |
| --- | --- | --- | --- |
| `DST_SERVER_STATISTICS` | `--statistics` | `true` | Play intervals, deaths, revivals and production |
| `DST_SERVER_GAME_LOGS` | `--game-logs` | `true` | Full structured game events for subscriptions, journal and configured OTLP outputs |

Set the switches independently and restart the Agent.
For instance, `--game-logs=false` keeps statistics, control, operational logs, saves and recovery enabled.
Recording begins on first use without backfilling old logs.

```python
from datetime import UTC, datetime
from dst_server import LocalHost

host = LocalHost("/srv/dst")
report = await host.get_player_stats(
    survivor_id="KU_example", since=datetime(2026, 12, 19, tzinfo=UTC)
)
print(report.total.playtime, report.total.products, report.incomplete)

page = await host.read_activity(7, survivor_id="KU_example", kinds=["play", "death"])
next_page = await host.read_activity(
    7, survivor_id="KU_example", kinds=["play", "death"], after=page.next
)
```

```rust
use dst_server::{LocalHost, activity::{ActivityKind, ActivityOptions, StatsOptions}};

let host = LocalHost::new("/srv/dst");
let report = host.get_player_stats_with("KU_example", StatsOptions {
    rooms: Some(vec![7, 8]),
    ..Default::default()
}).await?;
let page = host.read_activity_with(7, ActivityOptions {
    survivor_id: Some("KU_example".into()),
    kinds: vec![ActivityKind::Play, ActivityKind::Death],
    ..Default::default()
}).await?;
```

### Reading a Report

Use room numbers on a host and `RoomId(node, number)` with `Manager`.
`get_player_stats` covers authorized rooms from their individual recording starts to a common query time.
Queries read the databases independently of the management queue.
Check `incomplete`, `failures` and each room's `gaps` before using the totals.
Reports show ongoing gaps as soon as they affect the query window.
`read_activity` includes a gap once it ends.
Explicitly requested unauthorized rooms appear in `failures` while other rooms contribute normally.
Recording errors appear in `telemetry.statistics_error` and leave the game running.

- Time windows include `since` and exclude `until`, with both bounds rounded up to milliseconds.
  Use timezone-aware Python datetimes or Rust `DateTime<Utc>`.
  Future time appears as a `future` gap.
- Playtime includes loaded characters, ghosts and idle players, excluding selection, migration and simulation pauses.
  It ends at the last confirmation, normally updated every 60 seconds.
  With an explicit `until`, recheck `awaiting_confirmation` gaps after the next update.
  Total playtime merges overlaps across rooms, while action and product counts add up across rooms.
  See `by_character` for character time and `report.rooms[room_id].by_shard` for shard time.
- `kills` includes indirect and epic kills and deliberate inventory kills by stack size, excluding neglect.
  `revivals` counts being revived and `rescues` counts reviving others.
  `actions` counts operations and `products` counts confirmed items by prefab.
  Collecting a dish credits the action to the collector and the food to the known chef.
  Roasting credits both to the cook.
  A fish that falls back into the water counts as a catch with no product.
  Unknown yield (`products=None`) increments `incomplete_products`, while an empty map confirms zero products.

### Paging & Backup

`read_activity` returns settled records in insertion order, 500 by default and up to 5,000 per page.
Filter by `survivor_id` (either participant), `kinds`, `shards`, `since` or `until`.
Python accepts lists or tuples for `kinds` and `shards`.
Save `page.next` per room and filter after committing each page, even if no records matched.
Omit filters to replicate the entire feed.

Use `backup_activity(7, path)` to back up a running room to a new file.
Copying only `.dst.turso` can miss commits in the write-ahead log.
Stop the Agent before `LocalHost.restore_activity(7, path)`.
Restore replaces the database and closes active sessions at the last confirmation.
The interval from backup to restore is a gap even for an empty room.
On `stale_reference`, resync the room with a fresh cursor.
Game archives and rollbacks leave this database alone.
Authorize `player_stats`, `activity` and `backup_activity` separately on remote hosts, along with the allowed rooms.
A backup contains every player's records for that room.

If restore reports that the existing activity database appears damaged, it leaves the database in place.
Stop the Agent and all other processes accessing the database, including readers and backup jobs.
Move `.dst.turso` and any `.dst.turso-wal` and `.dst.turso-tshm` files to a private directory outside the room.
Retry the restore once the files are together in that directory.
If the main file is missing, leftover sidecars block both creation and restore.
For invalid backups, busy locks or permission errors, leave the files in place and resolve the error first.

## Live Subscriptions & Journal History

Subscribe to `events`, `lifecycle` or `logs` on the room socket.
Process every batch including the final `closed=True` batch and check `batch.dropped`.
Use `subscribe_history(host, number)` and `live.backfill(since, until=end)` to reconcile overlapping journal windows.

Use `host.read_history(selection)` for one page or `iter_history(host, selection)` to iterate.
Persist `page.checkpoint` with your aggregates to resume the same `HistorySelection`.
For `manager.read_history(node, selection)`, per-call limits override manager, host and native defaults in that order.
Pass a single host such as `manager.nodes["east"]` to `iter_history` and `read_timeline`.

The following query counts meals observed yesterday in UTC, allowing for journal entries received after midnight.

```python
from datetime import UTC, datetime, timedelta

from dst_server import LocalHost
from dst_server.history import EventFilter, read_timeline

host = LocalHost("/srv/dst")
now = datetime.now(UTC)
until = now.replace(hour=0, minute=0, second=0, microsecond=0)
timeline = await read_timeline(
    host,
    host.node,
    [299],
    since=until - timedelta(days=1),
    until=until,
    receipt_until=now,
    filter=EventFilter(events=("dst.player.ate",)),
)
print(timeline.count_by(field="data.food"))
print(timeline.public_summary())
```

- Journal queries select by receipt time, while `record.observed_timestamp_ns` marks Agent observation time.
  `timeline.replay_by_run()` orders events within a shard run by game tick, monotonic time and sequence.
- A `userid` filter matches any participant, including both eater and feeder.
  Check `record.participants()` to identify the role.
- `merge_history` deduplicates by `(RoomId(node, number), uid)`.
  Conflicting copies are excluded and set `timeline.incomplete`.
- Before interpreting an empty result, check `timeline.incomplete`, `timeline.failures` and `page.rejections`.
  A preceding `coverage_only=True` scan can establish initial capture settings.
  `coverage.capture_for(event_name).captured` requires recording to be enabled and all hooks for that event to be active.
  Journal output also requires `recording["game_logs"]`.
  Use `timeline.public_summary()` to omit raw identifiers and text.

## OTLP Export & Netdata

Set `OTEL_EXPORTER_OTLP_ENDPOINT` for all signals or a signal-specific endpoint such as `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`.
Built-in rooms disable traces by default, with `OTEL_TRACES_EXPORTER=otlp` to enable them.
Set an individual exporter to `none` or use `OTEL_SDK_DISABLED=true` to disable all exports.
Filter by `dst.cluster.name` and check `dst.telemetry.exporter_health` for local export failures.
For the Netdata `otel-plugin`, pass `RoomStream.from_journal(room_record)` from a trusted record to `NetdataLogs.search`.

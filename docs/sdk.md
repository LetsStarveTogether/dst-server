# Rust and Python SDK Entry Points

Import common clients and configuration types from `dst_server`.
Import filters, option types and detailed results from the module that owns the operation.
For example, `KleiClient` is a root import and `RoomFilter` lives in `klei`.

## Choose an Input

| Task | Input | What happens to existing game progress |
| --- | --- | --- |
| Generate a new world | `ClusterConfig`, JSON file, directory or `Save` | Uses configuration only and leaves the source untouched |
| Create a managed room | Room number and configuration, path or `RoomSpec` | Creates a new room with its own deployment |
| Read an existing world | `Save::open` in Rust or `await Save.open(...)` in Python | Preserves shard names, session IDs and player paths |
| Restore a backup | Archive and an explicit restore level | Replaces the selected data in the destination |

Use `ClusterConfig::from_files` for a set of in-memory files, `from_file` for JSON and `from_dir` for a native directory.
Read a single file such as `cluster.ini` with its own type, `ClusterSettings::from_file`.
See [room configuration](rooms.md) for the distinction between omitting a field, clearing it and setting it.

## Generate a World

In an async Rust function returning `dst_server::Result`, call `maps::generate().await?` for the default survival world.
Use the directory names as seed keys when overriding the defaults.

```rust
use dst_server::{ClusterConfig, Result, maps};

async fn generate(config: &ClusterConfig) -> Result<maps::Generation> {
    let mut options = maps::GenerateOptions::from_source(config);
    options.seeds = Some([("Master".into(), 0), ("Caves".into(), 4827569)].into());
    maps::generate_with(options).await
}
```

Python accepts the same inputs as keyword arguments.
Run this example inside an async function.

```python
from dst_server import ClusterConfig, maps

world = await maps.generate(
    source=ClusterConfig(),
    seeds={"Master": 0, "Caves": 4827569},
)
image = await world.shards["Master"].map.render("png")
```

A missing seed follows the game's clock rule for that shard.
Zero is an explicit seed.
For one map use `generate_surface(seed)` or `generate_cave(seed)`.
Use `maps::Generator` to reuse options across calls and `generate_many` for bounded concurrency.
The [map guide](maps.md) covers custom shard names, retries, sampling stages and the optional local game engine.

## Locate an Earlier Operation

| Earlier entry point | Current entry point |
| --- | --- |
| `settings`, `configuration` | `config` for configuration models and validation, `rooms::Catalog` for presets and templates |
| `rooms::Room` as creation input | `RoomSpec` with a separate destination number, or a plain `ClusterConfig` |
| `deployment`, `policy`, `mods` | `config` for settings and schedules, [management](management.md) for deployment and Mod operations |
| `worldgen`, `worldgen_batch` | `maps` for generation, `maps::seeds` for tasks, layouts, preview and search |
| Low-level map reads and snapshot selection | `maps::read`, `maps::decode`, `MapView` and `saves::Save` |
| `archive` | [Archive import, export, upload and restore](rooms.md#inspect-or-restore-an-archive) |
| `host::Host`, Python `Host`, `remote::RemoteHost` | `LocalHost` and `RemoteHost` for a single node, `Manager` and `RoomId` across nodes |
| Python `Client` and direct game RPC | `AgentClient` for typed operations, `call` for an explicit RPC and `subscribe` for live events |
| `external`, `lobby`, `room` | `klei`, `KleiClient.get_lobby` and `KleiClient.get_room` |
| `steam::Client::published_file_details` | `SteamClient` and `get_published_file_details` |
| `events`, `logs`, Python root log queries | `events` for event models, `logs` for [raw queries](log-queries.md) and cursors |
| `logs::history`, `live_history`, `telemetry_history`, `timeline` | `history` for source-bound checkpoints, replay and merged timelines |
| `lua`, `annotations`, `scripts`, `probe`, Python `inspect` | `tools` for Lua, annotations, script bundles and diagnostics |
| Rust `cli` | `tools::run_cli`, shared by the native binary and Python command |
| Rust `room`, `agent`, `driver`, `rpc`, `status`, `observability`, `telemetry` | `runtime::RoomRuntime` and the corresponding `runtime` modules for embedding |
| Rust `model`, `files`, `process`, `recovery`, `preloader`, `validation` | Root `Result` and `Error`, public runtime models and file operations under `runtime`, internal helpers are private |

Rust uses the short method for defaults and the `_with` variant for options.
Python uses keywords and the CLI uses hyphenated flags.
Use `start_with` with `StartOptions`, `await host.start(7, timeout=300)` or `dst-server host start 7 --timeout 300`.
Rust timeouts use `Duration`, while Python and the CLI take seconds.

Python returns typed objects and exposes `to_dict()` for serialization.
Handle a failed call with `DstError` and inspect each result when an operation covers multiple targets.
For a cancelled batch, `BatchCancelled.results` retains the last known state of each target.
The [Rust example](../tests/consumer/src/lib.rs) compiles against the public crate.
The [Python checks](../tests/rust/consumer.py) run against an installed wheel.

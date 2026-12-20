# Don't Starve Together Dedicated Server

English · [简体中文](README.zh-Hans.md) · [Releases](https://github.com/LetsStarveTogether/dst-server/releases)

Use the CLI and the Rust or Python SDK to host Don't Starve Together rooms, generate worlds and inspect saves.
Each room runs in one Podman container under systemd, with a resident Agent supervising all shards.
The SDK also provides gameplay statistics, local asset tools and Klei and Steam clients.

```mermaid
flowchart LR
    Manager["Rust / Python Manager"] -->|local| Host["Host CLI / LocalHost"]
    Manager -->|RemoteHost · mTLS| Node["host serve"] --> Host
    Host -->|systemd + Podman| Agent
    Client["CLI / AgentClient"] <-->|Unix socket| Agent
    Agent <-->|commands & events| Game["Master / Caves shards"]
    Agent -->|stdout| Journal["systemd journal"]
    Agent -->|optional OTLP| Backend["Telemetry backend"]
```

## Installation

- Install the Python SDK and CLI with `pip install dst-server` on Linux x86_64 with CPython 3.15.
- Download `dst-server-linux-x86_64` from [Releases](https://github.com/LetsStarveTogether/dst-server/releases).
  The CLI and wheel target glibc 2.36 or later and link the archive codecs statically.
- For hosting, pull the matching container image with `podman pull quay.io/wh2099/dst-server:latest`.
- Rust projects can use `dst-server` or the standalone `dst-worldgen` and `dst-assets` crates.
  Building `dst-server` requires Rust and a C toolchain for AWS-LC.
  Cargo builds the archive codecs and compiles the Cap'n Proto schemas in Rust.

`just build` tests a wheel built for the local machine.
Use the release container to export the CLI, manylinux wheel and source distribution.

```sh
podman build --target distributions --output type=local,dest=dist .
```

## Generate a Map Offline

The Rust engine runs without a game installation or server token.

```sh
dst-server map generate-surface 694927 --output forest.png
```

## Open a Room

Use a Linux x86_64 host with systemd and Podman Quadlet.
Store your Klei cluster token in `/run/secrets/dst_cluster_token`.

```python
import asyncio
from pathlib import Path

from dst_server import ClusterConfig, LocalHost, RoomSpec
from dst_server.config import DeploymentOptions

token = Path("/run/secrets/dst_cluster_token").read_text().strip()
spec = RoomSpec(
    cluster=ClusterConfig(cluster_name="Forest 299", token=token),
    # Maps container UID/GID 1000 to host root for a root-owned directory.
    deployment=DeploymentOptions(volume_idmap="uids=0-1000-1;gids=0-1000-1"),
)
asyncio.run(LocalHost("/srv/dst").create(room=299, source=spec))
```

```sh
dst-server host start 299
dst-server host status 299
dst-server call list_players --socket /srv/dst/299/.dst-agent.sock
```

## Guides & Discovery

Use `dst-server --help` for CLI commands and `dst-server describe` for RPC schemas.
Add `--shard` to see shard calls.
The repository includes [Rust](tests/consumer/src/lib.rs) and [Python](tests/rust/consumer.py) SDK examples.
Run `just` in the checkout to list development tasks.

| Guide | Covers |
| --- | --- |
| [Room Hosting & Fleet Management](docs/hosting.md) | Quadlet setup, config & archive rules, schedules, recovery, mTLS `host serve`, `Manager` batches & source builds |
| [Maps & World Generation](docs/maps.md) | Rendering layers, offline Rust generation, seed/map search & dedicated server jobs |
| [Native Save Inspection](docs/saves.md) | World/player snapshot parsing, entity queries & `KLEI 1` / `KLEI 1D` container codecs |
| [Official Game Assets & Scripts](docs/assets.md) | Recipes, tech, loot, skins, KTEX/atlas, 2D animation, FMOD audio (WAV/Opus), `.po` & vanilla scripts |
| [Observability & History](docs/observability.md) | Player statistics, room activity, live streams, journal history & OTLP/Netdata |

[Steam Group](https://steamcommunity.com/groups/lst99) · [Discord](https://discord.gg/4N3aeNsFt8)

# Room Hosting & Fleet Management

English · [简体中文](hosting.zh-Hans.md)

## Host Setup & Container Images

Use the same release for the CLI or Python wheel, container image and `host serve` nodes.
Generated Quadlets use `Pull=never`, so pull the image manually or enable `podman-auto-update.timer`.
The game runs as UID/GID 1000 in the container.
For a root-owned directory use `DeploymentOptions(volume_idmap="uids=0-1000-1;gids=0-1000-1")`.
Adjust the mapping for other owners.
Use `--user` or `LocalHost(..., user=True)` for user systemd services.

To build a matching image from this checkout, run these commands.

```sh
game_version=$(python3 tools/image_versions.py)
podman build --target game --build-arg GAME_VERSION="${game_version:?}" -t localhost/dst-server:rust .
```

To use this local image, add `image="localhost/dst-server:rust"` to the `DeploymentOptions` in the [README example](../README.md).

## Configuring Rooms

`create` and `replace_config` read configuration from a `ClusterConfig`, `Save`, JSON file or native directory.
They neither copy progress nor execute Lua.
Use a `RoomSpec` with `create` to include deployment and policy.
Pass `spec.cluster` to `replace_config` to preserve deployment and policy.
For native presets use `Catalog()`, for bundled LST rooms use `Catalog.lst()`, or supply `Catalog(definition)`.
Room numbers range from 0 to 299.

| Change | Required room state |
| --- | --- |
| Policy | Online changes allowed |
| Cluster settings | Stop the games |
| Deployment, published ports, shard names or template | Stop the service |

`dst-server host edit` updates both native files and the Quadlet.
Before enabling a custom preset, place its `.wsp` or `.wgp` file in the target shard's `save/world_presets/` directory.
The shard names `trash`, `Agreements` and `banned_mods.txt` are reserved.
Use `room.with_field` and `room.without_field` for edited copies or `edit_fields` to validate changes together.
Omitting `token`, `mod_settings` or `downloads` preserves the existing value.
Clear them with `""`, `ModSettings()` or `WorkshopDownloads()` respectively.
`AgentClient.patch_config` sends only explicit settings and returns `changed` files and `policy_changed`.
An empty patch sends no request.

For a loaded player, read `vitals.health` and `state.followers` on `(await client.get_player(userid)).player`.
Use `client.call()` for raw fields added by Mods.

Use `get_public_info` for public room details.
Python `to_dict()` and Rust `serde_json::to_value(&room)` hide credentials and deployment variable values.
Keep `to_files()`, `render()`, Rust `room.to_value()` and `dst-server config files` output private.

## Schedules & Recovery

- Outside `Policy.schedule` the Agent saves and stops shards while keeping the container and socket available.
  `host start` and `restart` wait for ready shards during open hours and a ready Agent with stopped shards otherwise.
  `host stop` stops the container and suspends schedules.
- A configuration error exits the Agent with status 78 to prevent a restart loop.
  Correct the error and run `dst-server host restart N`.
- After two consecutive startup decode failures on the same world, the Agent checks snapshots offline.
  Rollback uses the newest valid snapshot common to all shards, at most three snapshot numbers back.
  If the offline process exits on `SIGSEGV`, recovery still requires a complete, verified catalog or rollback receipt.
  Another automatic rollback requires 30 minutes of continuous healthy uptime.
- `policy.mod_auto_update` defaults to checking Workshop versions every five minutes.
  `host.get_mod_check(7)` returns the latest result.
- Back up `.dst-server.json` for policy, pending maintenance and recovery state.
  A native crash during shutdown counts as a failed stop and requires a fresh container.

## HTTP Proxies

Klei, Steam and S3 uploads default to `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY`.
A client or upload override takes precedence over `set_default_proxy`, which affects future clients and uploads only.
An explicit URL routes HTTP and HTTPS through that proxy, overriding `NO_PROXY` and `AWS_PROXY_EXCLUDES`.
Use `env` to restore environment rules, including AWS proxy settings for S3.

| Route | Rust `proxy` field | Python `proxy=` or `archive upload --proxy` |
| --- | --- | --- |
| SDK default | `None` | Omit |
| Environment | `Some(Proxy::Environment)` | `"env"` |
| Direct | `Some(Proxy::Direct)` | `"direct"` |
| HTTP(S) proxy | `Some(Proxy::Url(url))` | URL |

In Rust, `dst_server::set_default_proxy(Proxy::Url(url))?` sets the SDK default.
In Python, `dst_server.set_default_proxy(url)` sets it and `dst_server.set_default_proxy()` resets it.
For example, `KleiClient(proxy="direct")` bypasses the configured proxy.
The game's native Workshop downloader uses `DST_SERVER_MOD_PROXY` separately.

## Saves & Archives

Exports use 7z. Imports accept the [same formats as save inspection](saves.md).
Use `archive_root` (`--archive-root`) to name the top directory of a dedicated server archive.
Stop the games before export so each shard completes its final save.
Shared exports exclude credentials, permission lists, installed Mods, `trash/`, `.dst-server.json` and `.dst.turso`.
Back up [player activity](observability.md#player-statistics-and-recording) separately.

```sh
dst-server archive export 299 --output room-299.7z          # add --client-compatible for a client slot
dst-server archive upload 299 --bucket my-saves             # multipart S3/R2 via AWS_* env or flags
dst-server archive import room-299.7z                       # inspect before restoring
dst-server archive restore room-299.7z /srv/dst/299 --level runtime
```

| Restore Level | Replaced in Destination (Stop Service First) |
| --- | --- |
| `data` | World/player saves, snapshots, shard indexes, and game progress |
| `runtime` *(default)* | `data` + Mod settings, downloads, world overrides, and referenced custom presets |
| `all` | `runtime` + `cluster.ini` and each `server.ini` (check Quadlet ports before restarting) |

All levels retain the destination token, password, Steam group rules, permission lists and activity database.
Restore clears runtime recovery and pending maintenance state in `.dst-server.json`.
Archives support up to 100,000 entries and 2 GiB each for compressed and unpacked data.

## Multi-Host Management

Run `host serve` with a dedicated mTLS client CA, an explicit room scope (`--room` or `--all`) and an allowlist.

```sh
dst-server host --root /srv/dst serve \
    --bind 192.0.2.7:9443 --node east --room 7-8 \
    --ca /run/secrets/operators-ca.pem \
    --cert /run/secrets/east.pem --key /run/secrets/east.key \
    --allow list,public_info,status,deploy,start,stop,gentleman_shutdown,call.save,history,export \
    --catalog /etc/dst/rooms.json --token-file /run/secrets/cluster_token
```

Tokens and catalogs stay on the node.
Clients select rooms and allowlisted operations and cannot submit arbitrary configurations or Lua.
Set `server_name=` when using an IP address with a DNS certificate.
In an async Python context, use `RoomId(node, number)` to address rooms across hosts.

```python
from dst_server import LocalHost, Manager, RemoteHost, RoomId
from dst_server.management import GentlemanShutdown

east = RemoteHost(
    "east",
    "east.example.org",
    9443,
    ca="/run/secrets/hosts-ca.pem",
    cert="/run/secrets/operator.pem",
    key="/run/secrets/operator.key",
)
notice = GentlemanShutdown(
    message="Maintenance in {remaining}s.", interval=10, delay=120
)
async with Manager([LocalHost("/srv/dst"), east]) as manager:
    results = await manager.batch(
        rooms=[RoomId("local", 7), RoomId("east", 7)],
        operation=notice,
        concurrency=2,
        stop_on_error=False,
    )
```

- Calls through the same Host or Manager queue by room.
  After cancelling a submitted write, use `await host.wait()` or `await manager.wait()` to wait for completion.
- Batches accept up to 1,024 distinct rooms, return results in input order and serialize operations per room.
  Reads default to `concurrency=8, stop_on_error=False` and writes to `concurrency=1, stop_on_error=True`.
  Check `RoomOutcome.state` and `submitted` before retrying.
  The SDK never retries an `unknown` write automatically.
  Cancelling a Python batch raises `BatchCancelled` with the latest results in `exc.results`.
- `GentlemanShutdown` saves and stops empty rooms immediately and announces a countdown in occupied rooms.
  If the occupancy check or first notice fails, the room stays open.
- `LocalHost(command_timeout=...)` applies only to systemctl.
  Use `timeout` on individual game calls to override their defaults.
- `manager.export(room_id, require_stopped=True)` checks for an inactive service and locks the room during reads.
  Upload from the caller to keep S3/R2 credentials off game nodes.
  Remote waits default to 900 seconds and cap at 1,200 seconds.
  A server allows 32 connections, one active export and downloads of up to 2 GiB.

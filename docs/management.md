# Manage Rooms Across Hosts

`LocalHost` manages rooms on one machine and `RemoteHost` connects to a machine running `dst-server host serve`.
Both take a room number.
Use `Manager` in Rust or Python to address rooms across nodes by `RoomId(node, number)`.
Each host owns its directory, systemd manager, Quadlets and connections to room Agents.
The Agent socket remains local even when remote management is enabled.

## Configure a Node

Run the service under the account that manages the target rooms.
Use a dedicated client CA for this listener.
Every client certificate accepted by that CA receives the same room selection and permissions.
Use separate trust domains and listeners when operators need different access.
Keep keys and deployment secrets readable only by the service account.

This example enables the two assigned slots on the east node.
Replace the bind address with an address on that machine.
Use a server certificate whose subject alternative names include `east.example.org`.

```sh
dst-server host --root /srv/dst --quadlet-dir /etc/containers/systemd serve \
    --bind 192.0.2.7:9443 --node east --room 7-8 \
    --ca /run/secrets/operators-ca.pem \
    --cert /run/secrets/east.pem --key /run/secrets/east.key \
    --allow list,public_info,status,deploy,start,stop,gentleman_shutdown,call.save,history,export \
    --catalog /etc/dst/rooms.json --token-file /run/secrets/cluster_token
```

Select `--room` explicitly or grant `--all` for every slot, including future rooms.
The server prints one JSON line with its node and bound address when ready.
SIGINT and SIGTERM close the listener and drain accepted work.
Use `--user` for user systemd services.
The listener is opt-in and requires both a server identity and authenticated clients.

| Permission | Effect |
| --- | --- |
| `list` | List managed rooms in scope with service status and individual errors. |
| `public_info` | Read selected room settings and published game ports. |
| `status` | Query a specific service and optionally the game. |
| `deploy` | Create the numbered room from the node's catalog. Existing rooms are preserved. |
| `start`, `stop`, `restart`, `wait_ready` | Manage the service or wait for readiness. |
| `gentleman_shutdown` | Stop a room after warning connected players. |
| `update_mods`, `set_policy` | Update Mods or change room policy. |
| `history` | Read structured journal pages for authorized rooms. |
| `export` | Download a game archive. |
| `call.<method>` | Allow one of the supported game methods below. |

Available game methods are `save`, `rollback`, `rollback_to_day`, `rollback_to_snapshot`, `regenerate`, `reset`,
`list_snapshots`, `announce`, `pause`, `health`, `presence` and `list_players`.
For example, `call.save` allows a save request.
A save reply confirms acceptance and persistence may finish later.
`regenerate` generates a new world while `reset` reloads a snapshot.
The service rejects arbitrary Lua, configuration edits and raw diagnostics.
Treat status, historical events, player information and downloads as private management data.

The node reads its [catalog](rooms.md#build-your-own-catalog), token and optional `--cluster-key-file` at startup.
Deployment requires a token file and an explicit choice of plan.
Use `--catalog PATH` for your own plan or `--lst` to opt into the packaged LST settings,
including the community identity, port allocations and private telemetry endpoint.
Omit the token and these options for a node without `deploy` permission.
The caller sends only a slot number for deployment.
Update local configuration or credentials by restarting the listener.
The service omits local command diagnostics from its replies.
A journal warning is still reported so that readers can flag partial results.

## Embed the Manager

Use one node name per host.
Register each physical host only once, even if it can be reached through multiple addresses.
The pair of node and integer slot identifies a managed room, independently of names in public Klei listings.
Use the same node name for [historical observations](log-queries.md#merge-observations-across-sources).

```python
from dst_server import LocalHost, Manager, RemoteHost, RoomId
from dst_server.management import GetPublicInfo

local = LocalHost("/srv/dst", "/etc/containers/systemd")
east = RemoteHost(
    "east",
    "east.example.org",
    9443,
    ca="/run/secrets/hosts-ca.pem",
    cert="/run/secrets/operator.pem",
    key="/run/secrets/operator.key",
)
rooms = [RoomId("local", 7), RoomId("east", 7)]
async with Manager([local, east]) as manager:
    results = await manager.batch(rooms, GetPublicInfo())
    for result in results:
        print(result.room_id, result.state, result.value, result.error)
```

Run snippets with `await` inside an async function.
Use `await manager.list_rooms()` to discover rooms and `await manager.get_status(room_id)` to inspect one.
The list preserves failures per node and per room.
Use `nodes`, `numbers`, `active` and `template` to narrow the result.
Template filtering also requires `public_info`.
`await manager.deploy(RoomId("east", 7))` asks the east node to use its own catalog and credentials.
For a new local room, call [`local.create(number, source)`](rooms.md#configure-a-new-room).
The remote service accepts only the requested number for deployment.
It rejects arbitrary configurations and Lua.

Both `LocalHost` and `RemoteHost` provide `start`, `stop`, `gentleman_shutdown`, `restart`, `wait_ready`, `announce`,
`update_mods` and `set_policy` with the same arguments.
Remote permissions still apply to every call.

```rust
use dst_server::{LocalHost, Manager, Result, RoomId, management::GetStatus};

async fn show_status() -> Result<()> {
    let local = LocalHost::new("/srv/dst");
    let manager = Manager::new([local.into()])?;
    let rooms = [RoomId::new("local", 7)?, RoomId::new("local", 8)?];
    for row in manager.batch(&rooms, GetStatus).await? {
        println!("{:?} {:?}", row.room_id, row.state);
    }
    Ok(())
}
```

In Rust, `local.start(7).await?` returns a `HostStatus`.
Use `start_with` and `management::StartOptions` for a custom `Duration` or to disable waiting.
The latter form returns `LifecycleResult::Status` or `LifecycleResult::Submitted`.
A Rust batch returns one `management::RoomOutcome<T>` per room with the individual `result`.
In Python each `dst_server.RoomOutcome` has a `value` or `error`.
Inspect `code`, `message` and `details` on failures.
Use `to_dict()` when a serialized result is needed.

Use `await east.start(7, wait=False)` to receive a `Submission` as soon as systemd accepts the job.
The shared Python operations such as `start` and `get_status` take `room` as their first argument.
Pass a number on a Host and a `RoomId` on a Manager.
With the default wait, `await east.start(7)` returns a `HostStatus` after the readiness checks.
The Agent's `get_status()` returns a `GameStatus` with the current shard state.
After `restart(wait=False)`, `wait_ready()` waits for systemd to finish the job before checking the Agent.
If a shard reports a conflicting identity, the room must pass a fresh connection check before saving or regenerating.

## Gentleman Shutdown

The name honors Wilson, the [Gentleman Scientist](https://www.klei.com/games/dont-starve/).
Use `await host.gentleman_shutdown(7)` for one room.
For several rooms, submit `GentlemanShutdown` with `manager.batch`.
Set `concurrency` and `stop_on_error` explicitly to run independent shutdowns in parallel.

```python
from dst_server.management import GentlemanShutdown

notice = GentlemanShutdown(
    message="Maintenance in {remaining} seconds. Please find a safe place.",
    interval=10,
    delay=120,
)
async with Manager([local, east]) as manager:
    results = await manager.batch(rooms, notice, concurrency=2, stop_on_error=False)
    for result in results:
        print(result.room_id, result.state, result.error)
```

The Agent checks every shard once, including caves.
An empty room saves and stops immediately.
A connected client counts as present even during character selection.
In an occupied room the Agent immediately announces `同志们，{remaining} 秒后关服维护啦 (｡･ω･)ﾉ` by default.
The countdown starts when the game confirms the first announcement.
The Agent updates the message every `interval` seconds (default 10) for `delay` seconds (default 120).
The default countdown goes from 120 to 10 in steps of 10.
The Agent starts shutdown at the deadline without another reminder.
Use a positive interval and a nonnegative delay.
Setting `delay=0` sends one announcement in occupied rooms.
An unreliable occupancy check or unconfirmed first announcement fails the request and leaves the game running.
The Host confirms clean service exit before returning `HostStatus`.
Remote nodes must explicitly allow `gentleman_shutdown`.

Omit `message` for the default countdown or supply your own text.
Plain text repeats unchanged.
Use `{remaining}` for seconds or `{minutes}` for minutes, both rounded up.
Use `{when}` for a Chinese time phrase such as `将在30秒后`.
Use `{{` and `}}` for literal braces.
Blank messages, unknown placeholders and unbalanced braces fail validation before any room receives the request.

Rust callers pass `management::GentlemanShutdown` or `management::GentlemanShutdownOptions` to `batch`.
The CLI accepts the same operation for local rooms.

```sh
dst-server host run --room 7-9 '{"operation":"gentleman_shutdown"}'
```

## Batch and Archive Semantics

The Manager accepts up to 1024 distinct room IDs and returns results in input order.
Read-only requests default to concurrency 8 and continue after an error.
Mutating requests run one at a time and stop on the first failure or unknown outcome.
Use `concurrency` and `stop_on_error` to override these defaults.

```sh
dst-server host restart --room 9,7,12-14
dst-server host status --room 9,7,12-14 --concurrency 2 --batch-timeout 60
```

The restart visits 9, 7, 12, 13 and 14 in that order.
If 9 fails, the other rooms stay untouched.
The CLI rejects duplicate numbers and overlapping ranges before dispatch.
`--all` and the server's access list use set membership.

The Manager validates every target and node before queuing any work.
When a target is remote, it also checks protocol support, wait limits and encoded request size.
For example, a restart with a 1201-second wait exceeds the remote limit.
A mixed batch with that request changes no local or remote room.
Each node checks permissions at execution time, so a batch can still succeed on only some rooms.

| State | Meaning |
| --- | --- |
| `done` | The host confirmed the operation according to its normal contract. |
| `failed` | Inspect the error and its details, including any changes already applied. |
| `unknown` | The caller lost confirmation. Check the room before retrying. |
| `not_started` | The Manager did not dispatch this entry. |

`submitted` separately records whether the host acknowledged the request.
It can be true even when the final state is `unknown`.
Without an acknowledgement, a dispatched job can have `submitted=None`.
A job still waiting in the queue has `submitted=False`.

Connection timeouts, individual waits and the total batch deadline are separate.
The default lifecycle wait is 900 seconds.
Ordinary commands and log queries default to 120 seconds.
Use `host --command-timeout` for a single systemctl command and `host --log-timeout` for a finite log read.
The `timeout` on `manager.batch` (`--batch-timeout` on the CLI) includes queue time.
Each batch limits its own workers and serializes work on the same room within a Manager.
When provisioning has already published service files, the shared systemd reload can finish after the deadline.
Cancelling a Python batch raises `BatchCancelled`, an `asyncio.CancelledError` with a snapshot in `results`.
The Manager stops dispatching new work.
A later operation on the same room in that Manager waits for previously dispatched work to finish.
Use `await manager.wait()` or exit the context to drain jobs.
A remote node can keep working after the network connection closes.
The SDK never automatically retries a mutation with an unknown outcome.

When provisioning several rooms, the host reloads systemd once and reads back the rooms already written.
For example, if room 7 succeeds and room 8 already exists, room 9 stays unstarted by default.
Room 7 still participates in the reload.
If that step fails, check `applied=true` and the reported stage before making further changes.

### Download an Archive

```python
async with Manager([east]) as manager:
    with await manager.export(RoomId("east", 7), stopped=True) as archive:
        await archive.save(archive.filename)
```

`stopped=True` waits for a compression slot before locking the room and verifying that its managed service is stopped.
The lock is released once the files are in memory.
It does not stop games or restart them.
The default live export can read files from different saves.
Use the [archive guide](rooms.md) to distinguish a game archive from a full recovery backup.
Upload the returned archive from the caller to keep object store credentials on that machine.

## Transport and Limits

Rust and Python applications can connect to a running node with `RemoteHost`.
Rust applications can also embed `management::HostServer` with a `management::Service`.
The [Host interface](../crates/dst-server/schema/host.capnp) runs Cap'n Proto RPC over mutual TLS.
After authentication, `Host.hello` returns the node name and protocol version 4.
Upgrade the Host and its clients together.
The Agent and local clients also need matching builds.
The client verifies the server certificate name and logical node before sending a command.
The embedded Host calls Rust directly.
It uses [Room RPC](../crates/dst-server/schema/room_rpc.capnp) over the local Unix socket to contact each running Agent.
Commands, results, status and history checkpoints have explicit schemas.
History pages carry each telemetry record once as a `Room.Value`.
Local and remote readers use the same decoder to check event identity, timestamps and coverage.
The [local reply](../crates/dst-server/schema/room_reply.capnp) includes full diagnostics and editable configuration.
The Host masks diagnostics and sends only [public game replies](../crates/dst-server/schema/game_reply.capnp).
Clients verify the reply type against the request and its target.
Lua results, Mod extensions, snapshot metadata and OpenTelemetry attributes can carry arbitrary `Room.Value` data.
The local RPC also carries sparse cluster settings and individual field edits as `Room.Value`.
The SDK validates the cluster settings as `ClusterConfig` and checks each edit against its destination.
Set `server_name` when connecting to an IP address covered by a DNS certificate.
Each connection accepts one `Host.execute` call.
The server finishes accepted work even if the client disconnects.
A client that loses confirmation of a write reports `unknown` and never retries it automatically.
The limits are 32 simultaneous connections, 1 MiB per command, 32 MiB per reply and 2 GiB per download.
For a download, the reply contains the filename, byte count and an `Archive` capability.
Read `Archive.next` sequentially on that connection in 256 KiB chunks until the declared length is reached.
The final chunk can be shorter.
One remote archive transfer can run per server process, including the time spent sending it.
Concurrent downloads and requests that wait over 30 seconds for the same room return `busy` before dispatch.
Remote lifecycle waits, announcement completion budgets and notice delays are limited to 1200 seconds.
Mod maintenance itself can take longer.
Allow enough time for that work in the client's command timeout.
Both the local Agent and remote Host return `overflow` with `details.operation_succeeded=true` for oversized success replies.
If error details exceed the limit, the reply preserves the error code and confirmed submission or write status.
For history queries, reduce `page_size` and resume at the previous checkpoint.
The receiving client uses an anonymous temporary file and requires enough free space.

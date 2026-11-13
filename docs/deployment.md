# Room Deployment

Use one matched set of the Agent binary, Lua bundle and Python wheel for each room.
The Agent holds the room lock and owns every shard.
Its Unix socket stays available while the games are closed.
See the [room setup](../README.md#open-a-room) and [native acceptance checks](testing.md#native-verification).

## Build from Source

Install stable Rust, a C/C++ toolchain, Cap'n Proto, pkg-config, libarchive development files (3.7+) and uv.
Use the same checkout to build the CLI, Python bindings and image.

```sh
cargo build --locked --release -p dst-server --bin dst-server
export PATH="$PWD/target/release:$PATH"
uv sync --locked
game_version=$(uv run --no-sync python -c '
import asyncio
from dst_server import KleiClient
print(asyncio.run(KleiClient().get_latest_build(branch="release")))
')
podman build --target game --build-arg GAME_VERSION="${game_version:?}" -t localhost/dst-server:rust .
```

To use this image, pass `DeploymentOptions(image="localhost/dst-server:rust")` as the `RoomSpec` deployment.
The published release and beta images use `quay.io/wh2099/dst-server:latest` and `quay.io/wh2099/dst-server:beta`.
Generated units use `Pull=never`, so pull a published tag before starting the service.
Enable `podman-auto-update.timer` if you want systemd to update these tagged images and restart their rooms.

## Replacing a Running Deployment

1. Record the running digest and game build for each room, plus the Host wheel hash and Python ABI.
   Pin rooms to their current digests or suspend automatic updates before merging changes to shared channel tags.
2. Inspect each room's management state, maintenance phase, port mappings and nonempty `trash/`.
   Move manual backups outside the room before letting the game own this directory.
   Keep 0.6 rooms with a pending retry, recovery closure or unfinished rollback on the previous Agent.
   Complete the operation or inspect a copy before upgrading.
   On its first locked startup, 0.7 removes completed 0.6 fault records and preserves a consumed rollback allowance.
   An earlier 0.7 candidate's pinned rollback lacks the original player file evidence and requires operator review.
   After a rollback, wait until the room clears its used allowance before reverting to an earlier 0.7 candidate.
   Older candidates reject the saved list of participating shards.
3. Stage matching builds of the Agent image, Host, Python clients and bot.
   The [Room interface](../crates/dst-server/schema/room_rpc.capnp) and [Host interface](../crates/dst-server/schema/host.capnp) have new IDs for typed requests and replies.
   Keep the previous client available to manage rooms until their Agent is replaced.
   Test a release and a beta room on private copies with separate sockets, ports, credentials and Mod data.
   Check both shards can load, save, regenerate and move their previous session directories into that room's trash.
4. Announce the canary stop and save both shards.
   Check the native exit receipts and stop the service.
   Back up world data, management state, permissions, Mods and UGC outside the room.
   Preserve the room lock inode, the original ports and the opening schedule.
5. Install the candidate image and matching clients for one room, then reload systemd.
   Start the service according to its previous schedule.
   Inspect the effective restart settings and all shard identities.
   Keep new player progress on failure and verify that the previous image can load a copy before returning to that version.

## Resident Agent

Generated Quadlets use `Timezone=local`, `RunInit=true` and `Restart=on-failure`.
The shared `dst-.container.d/30-configuration-exit.conf` applies the restart settings to existing managed units.
Systemd restarts the room after 30 seconds and admits four starts in a 30 minute interval.
A configuration failure exits with status 78 and stops the service.
After fixing the reported path or a repeated failure, run `dst-server host restart N`.
The host rejects new offline Mod updates while systemd reports `failed`.
An explicit restart clears the service failure and lets the Agent resume pending maintenance.
Use `--no-wait` to return when systemd accepts the job.
To inspect effective settings for room 048, run the following command.

```sh
systemctl show dst-048.service -p Result -p ExecMainCode -p ExecMainStatus \
  -p Restart -p RestartUSec -p RestartPreventExitStatus -p StartLimitIntervalUSec -p StartLimitBurst
```

Reload systemd after installing the drop-in.

The Agent stays available during scheduled closures and after Mod maintenance exhausts its attempts.
It checks the policy on startup, every 30 seconds, and after configuration or maintenance changes.
At an opening it completes pending maintenance and recovery before starting all configured shards.
The Agent remembers processed openings and closing notices in memory.
Restarting it during an opening can trigger another Mod check or repeat a closing notice for the same minute.
At closure it saves and stops all games, keeping the container and control socket available.
Changing policy times or timezone takes effect through the same scheduler.

`host start` and `host restart` wait for all shards to be ready during opening hours.
Outside opening hours they wait for an available Agent with stopped games.
`host wait` checks that the service belongs to the selected room, then asks its current Agent about readiness.
`host status` also shows configuration problems that could affect the next start.
Use `host stop` to stop the container and suspend automatic operation.
`call stop` also shuts down the Agent after stopping games, including when a scheduled closure shortens the countdown.
These explicit stops exit with code `0`.
Abnormal game exits, forced termination and persistent control faults exit with code `1` for recovery in a fresh container.

`call restart` normally waits for replacement games to become ready within the same Agent.
If the schedule closes during its countdown, the Agent stops the shards and returns `restart: false`.
`call update_mods` persists the maintenance request and replies with `queued: true`.
If the host loses contact while waiting for maintenance, it reports `unknown` with `stage: wait` and `submitted: true`.
The current Agent runs the updater and then starts games if requested and permitted by the schedule.
With `restart: false`, it exits after completing maintenance.
A manual update can take over automatic maintenance queued during a scheduled closure.
An operator can also stop the Agent while that automatic update is queued.
With automatic updates enabled, a setup error at Agent startup appears in `status.agent.maintenance.error`
while the socket stays available.
A full `configure` request with explicit `downloads` can repair the Workshop setup while games are stopped.
For a dynamic `modsettings.lua` with unknown dependencies, edit the native setup directly
or supply `mod_settings` and `downloads` together.
For a queued maintenance request, check `host status` for the outcome and use `host wait` to confirm readiness.

### Service Stop Notices and Budgets

The first TERM or INT closes admission and gives accepted work a shared 180-second handoff deadline.
Controller and Room use the same deadline.
Cached room and shard status remain available during shutdown.
An unknown shard still returns `not_found`.
Other new calls return `not_ready`.
A healthy running master receives the default shutdown notice even when the room is empty or its player count is unknown.
Each announcement request has at most five seconds inside the Driver.
After the first true result, the Agent waits 60 seconds and sends a reminder after 30 seconds.
The final notice has at most another five seconds.
True confirms the game call, without confirming that each player saw it.
False, error or unknown first results continue directly to saving.
The Agent never resends a command with an unknown outcome.
Existing Stop, Restart, MOD or schedule deadlines are reused if earlier, including an explicit no-notice choice.
Stop, GentlemanShutdown, Restart and UpdateMods reserve that choice before the Controller records internal acceptance.
A signal before Room execution preserves the original notice choice.
The interrupted request still reports its actual result.
Internal acceptance establishes operation ownership and does not confirm final RPC success.
Schedule closure never adds another minute when it reaches its deadline.
Later TERM/INT signals end the remaining notice or cancel handoff waits and continue normal saving.
Kill retains its explicit forced-stop behavior.

The common native exit deadline is 370 seconds after the first signal, followed by KILL at 380 seconds if still needed.
Another caller cannot reset an earlier stop deadline.
Independent deadline enforcement still runs while Room ownership is held elsewhere.
After game output and request workers, the default stage allocation reaches 412 seconds.
Telemetry then allows 5 seconds for relays, 30 for logs, 30 for the SDK and 5 for local output, reaching 482 seconds.
RPC drain adds four seconds, for a total default allocation of 486 seconds and 54 seconds below Podman's 540 seconds.
OS reaping, synchronous IO, scheduling and SDK background work can exceed these application targets.
Completion still requires real exit reports.
Notice failure or handoff timeout alone does not turn a clean game exit into a failed save.
Abnormal or forced game exit still returns failure even if later cleanup succeeds.

Room waits for log exporter settlement before closing the metrics and tracing SDK, then closes local output.
This gives the final metrics collection a chance to observe log timeouts, shutdown drops and cleared pending counts.
It does not include that export's own result or later local output totals, and does not guarantee remote delivery.
Cancelled callers and repeated waits observe the same retained close operation.

The managed unit uses `StopSignal=SIGTERM`, `StopTimeout=540` and `TimeoutStopSec=600`.
Check effective Quadlet and systemd drop-ins before replacing it.
Podman fixes its stop timeout when it creates the container.
Systemd applies `TimeoutStopSec` separately to its stopping phases.

The default wait for `host start`, `host stop`, `host restart` and `host wait` is 900 seconds.
Pass `--timeout` in seconds for a slow restart.
Remote waits are limited to 1200 seconds.
Check status before resending timed-out work because the host may already have accepted it.
The [batch guide](management.md#batch-and-archive-semantics) explains how to distinguish acceptance from completion.

## Operations, Closure and Recovery

| Operation | Confirmation required |
| --- | --- |
| Host start or restart | Every configured shard loaded, control available and expected shard links ready. Outside opening hours, an available Agent with stopped games. |
| Save | The native command accepts the request and returns `true`. Persistence can finish later. |
| Stop | Every child exited with code zero, was reaped without forced termination, and drained its output without a protocol fault. |
| Reset or rollback | Requested worlds reloaded and the new runtime generation is ready. |
| Regenerate | New world identities and complete room readiness. |
| Player migration | The native command returns its acceptance boolean. Use player lookup to observe arrival. |
| Player modification | Execution result from the identified player. Lost confirmation becomes an unknown outcome. |
| Console | The submitted Lua chunk returned. Asynchronous game work needs its own confirmation. |

The Agent owns accepted operations independently of client waiters.
If it submits a world change and then loses confirmation, the caller receives `unknown` with the underlying error and shard.
Default completion budgets include the notice delay and up to ten seconds for its first and final requests.

| Request | Default 60-second notice | Explicit `notice: null` |
| --- | --- | --- |
| Stop | 230 seconds | 160 seconds |
| Restart | 1210 seconds | 1140 seconds |
| UpdateMods | 7210 seconds | 7140 seconds |

Kill keeps its 150-second budget.
The [gentleman shutdown](management.md#gentleman-shutdown) request checks occupancy before announcing.
Its completion budget is 175 seconds plus the requested delay, or 295 seconds by default.
A custom notice replaces the default delay.
Zero delay sends at most one immediate notice.
Omitting `notice` in a JSON call request keeps the default.
Explicit JSON null and Rust `None` disable it.
In Python, `AgentClient.stop()` uses the default notice and `AgentClient.stop(notice=None)` skips it.
Host update operations, including `LocalHost.update_mods()`, default to no notice.
Stop, Restart and UpdateMods perform their requested stop when the notice fails or returns false or unknown.
Invalid notice parameters are rejected before admission, and a failed native stop still prevents restart or MOD download.
Independent Announce calls preserve their result and error semantics.
Shutdown sends one native `c_shutdown()` per shard, allowing the game to perform its final save.
It then waits for exit, process reaping and output drainage.
Mods that disable saving can accept save requests and stop cleanly without creating a snapshot.
An abnormal exit or forced termination fails normal Stop.
Its error details retain each shard's exit status, actual termination flag and output drainage.
They also retain protocol errors and output counters.
The shared final `exit` summary is absent until process wait and reader cleanup complete.
Driver `failure` keeps its control error independently of the Process `protocol_error`.
`force_requested` records the caller's intent and `forced` records the actual termination.
Signal termination uses the negative signal number, such as `-6` for SIGABRT.
Explicit Kill succeeds when every child is reaped and its output drained.
It reports actual exit results with independent `force_requested` intent.
Save and stop results do not confirm disk persistence.
Each room allows one mutation at a time and returns `busy` for ordinary conflicts.
During service shutdown only cached Room and Shard Status remain available to new callers.
A timed-out or disconnected mutation is never automatically resent.
The Agent keeps the current operation and last result in memory.
A required shard failure stops the entire room.
Scheduled closure keeps the Agent running.
An explicit stop exits the container with code `0`.
Ordinary failures exit the Agent and let systemd restart the room with its latest saves.
Five minutes of continuous control failure in the same shard processes and generations triggers a room shutdown.
The service journal records the failing shards, command, launch source, error code and available native exit results.
The Agent reports Workshop and telemetry failures in their respective events.

On startup, the shard index must identify a session with a world file whenever the shard already has saves.
A missing or damaged index stops the room with the path to inspect.
Two independent starts that fail to decode the same world file in the same session trigger snapshot inspection.
Recovery selects the newest common snapshot earlier than the damaged file.
If a shard already failed to decode its copy of that snapshot, recovery checks whether the file has changed.
An unchanged bad target stops recovery before it alters any shard or uses the rollback allowance.
Each shard can move back at most three numbers from its highest world or player snapshot.
For example, a world at 54 with a player at 55 can return to 52, while a shared target of 51 stops the room for review.
Before truncation, the Agent records both the original and expected file digests for every shard in `.dst-server.json`.
The check covers player snapshots and the `savelocation` records that track travel between shards.
After interruption it verifies the entire room before changing a file.
It skips shards already at the target and applies the saved plan to shards still at their original state.
A different world, a new player save or a rewrite under the same number requires operator review.
After all receipts agree it records that the rollback was used and opens the room.
Until that record expires, startup reports a missing world for any configured shard that participated in the rollback.
A further automatic rollback requires 30 minutes of uninterrupted health across the same shards and world generations.

Normal closure preserves the last player activity time when every shard reports its final observation and exits cleanly.
After reopening, reliable observations from the same worlds resume the idle interval.
An abnormal exit, a world change or uncertain presence restarts the interval at the next reliable observation.

## Build and Release Resources

The Rust toolchain and Cargo lockfile are checked in.
The Python package has no runtime Python business dependencies.
Lua resources, the Cap'n Proto protocol schema and gameplay presets are compiled or packaged with the SDK.
Container builds install the native Agent and patch the game script ZIP using that same revision.
Certificate roots and timezone data are supplied by the runtime image and linked libraries.

The release manifest identifies the SDK package, Git revision, game build and channel.
It lists the size and SHA-256 of each downloadable artifact.
Native and Python artifacts also compile `SOURCE_REVISION` and `SOURCE_DIRTY` into their telemetry resource identity.
`SOURCE_REVISION` accepts a full 40- or 64-digit hexadecimal Git object ID.
`SOURCE_DIRTY` accepts `true`, `false` or `unknown`.
Absent revision yields no `dst.build.revision` and `dst.build.dirty="unknown"` regardless of the supplied clean flag.
A dirty build names its source baseline, without claiming the artifact equals that commit.
Container builds pass these inputs before compilation.
CI only claims `false` after checking the selected checkout is clean.
For a modified local build, pass the chosen baseline and `SOURCE_DIRTY=true` to both Cargo and maturin.
No runtime Git lookup or previously installed image manifest supplies these facts.
`dst.game.version` accepts at most 128 bytes from the canonical executable's `bin64/../version.txt`.
It accepts ASCII digits with trailing CR/LF, which also counts toward the byte limit.
The source must resolve to a regular file, including when accessed through a symbolic link.
Missing, unreadable, malformed, overlong or nonregular sources yield `unknown`, as do nonstandard installation layouts.
Writerless FIFOs are rejected without waiting for a writer, including when OTEL export is disabled.
Build and game facts are applied after environment resource attributes, so those attributes cannot replace them.
The `distributions` container target builds native and Python artifacts.
The `game` target creates the room runtime image.
CI checks Rust format/lints/tests, Lua 5.1 and LuaJIT contracts, and Python wrappers.
It also checks source distribution/wheel installation and CLI discovery.
Optional CI jobs run native game probes in disposable containers.

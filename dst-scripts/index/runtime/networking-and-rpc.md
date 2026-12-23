# Networking, NetVars, RPCs, Shards, and Voting

DST uses a server-authoritative networking model: server state flows out through C++ entity tags and **13 `net_*`
variable types**, while client and secondary-shard intents flow in through **alphabetically indexed, rate-limited,
tick-ordered RPC queues** and **hash-indexed user commands**.

## Replicated Network Variable Types (`scripts/netvars.lua`)

All netvars on an entity **must** be constructed in identical deterministic order on server and client prior to
`inst.entity:SetPristine()`. Server `:set(v)` replicates changes and fires `dirty_event` on clients before
`Update(dt)` runs; `:set_local(v)` mutates only the local machine and primes the server so a following `:set(x)`
always replicates (used by `net_event:push()` and `player_classified.currentstate`).

| NetVar Constructor | Width / Backing Type | Range / Capacity & Typical Usage |
| --- | --- | --- |
| `net_bool` | 1-bit boolean | Flags (`_iswet`, `_isriding`, `_issane`, `_cannotbepickedup`) |
| `net_tinybyte` | 3-bit uint | `0..7` (`stackable._maxsize`, fishing line tension, small enums) |
| `net_smallbyte` | 6-bit uint | `0..63` (equip slots, 12-bit stack-size halves, module slots) |
| `net_byte` | 8-bit uint | `0..255` (percentages, action codes, construction slot counts) |
| `net_shortint` / `net_ushortint` | 16-bit int / uint | `-32768..32767` / `0..65535` (vitals, action meters, timers) |
| `net_int` / `net_uint` | 32-bit int / uint | Large counters, attuned `source_guid` |
| `net_float` | 32-bit IEEE-754 | `_attackrange`, world moisture/temperature/snow floats |
| `net_hash` | 32-bit string hash | Accepts string or hash on `:set()`, returns uint32 `:value()` (`currentstate`) |
| `net_string` | UTF-8 byte string | Custom `named._name`, sentient weapon speech keys |
| `net_entity` | Replicated `Entity` ref | `combat._target`, `follower._leader`, inventory slot item pointers |
| `net_bytearray` / `net_smallbytearray` / `net_ushortarray` | Packed uint array | **Max 31 elements** (`actioncomponents`, `inherentactions`, mod action IDs) |
| `net_event` | `net_bool` pulse wrapper | `:push()` calls `set_local(true)` then `set(true)` for stateless event pulses |

## RPC Pipeline, Validation, and Tick-Causal Timeline (`scripts/networkclientrpc.lua`)

At load time, `networkclientrpc.lua` uses `orderedPairs` to assign deterministic wire codes to each handler table.
The dedicated server registers 82 client-to-server handlers in `RPC`, 15 server-to-client handlers in `CLIENT_RPC`,
and 12 inter-shard handlers in `SHARD_RPC`.
The skating requests `DriftFacing` and `PredictStopIceSkating` use `RPC`.
Mods register separate namespaces under `MOD_RPC[ns][name]`.

```mermaid
sequenceDiagram
    participant C as Client / Sender
    participant Cpp as C++ HandleRPC
    participant Lim as RPC_Queue & Limiter
    participant Wall as WallUpdate: HandleRPCQueue
    participant Stat as StaticUpdate: TickRPCQueue

    C->>Cpp: SendRPCToServer(RPC.LeftClick, ...) [stamped with sender tick T]
    Cpp->>Lim: Check RPC_Queue_Limiter[sender] < 20 (+5 per Mod RPC)
    alt Over Rate Limit
        Lim-->>Cpp: Drop packet & log warning
    else Within Limit
        Lim->>Lim: Append {sender, data, tick=T} to RPC_Queue
    end
    Wall->>Lim: Drain entries where RPC_Timeline[sender] is nil or == T
    Lim->>Wall: Lock RPC_Timeline[sender] = T; decrement limiter
    Wall->>Wall: Validate types/range (check*, IsPointInRange <= 64u) & run handler
    Note over Wall,Stat: Entries from tick T+1 wait in RPC_Queue!
    Stat->>Wall: TickRPCQueue() clears RPC_Timeline = {} on next 30 Hz static tick
```

- **Untrusted Boundary Guards**: Every `RPC_HANDLERS` entry validates argument types (`checkbool`, `checknumber`,
  `checkuint`, `checkstring`, `checkentity`, `opt*`), spatial reach (`IsPointInRange` `distsq <= 4096` = 64 units),
  rotation (`-180..180`), and converts boat-relative `(x, z)` back to world coordinates. Invalid payloads emit
  `"invalidrpc"` on `TheWorld`.
- **Pre-Spawn `USERID_RPCS`**: Handlers marked via `MarkUserIDRPC` (e.g., `PostActivateHandshake`, `GetChatHistory`,
  `SetClientAuthoritativeSetting`) receive raw `sender_userid` instead of `Ents[guid]` so lobby/loading clients can
  execute them before a player entity spawns.

## Multi-Shard Cluster Sync & Slash/Vote Commands

| Subsystem | Files | Core Mechanism |
| --- | --- | --- |
| **Multi-Shard Networking** | `shardnetworking.lua`, `prefabs/shard_network.lua` | Tracks `ShardConnected[world_id]` and `ShardPortals` (`worldmigrator`). When a secondary shard (Caves) reaches `READY`, syncs world settings via `SHARD_RPC.SyncWorldSettings` and binds open sinkhole/stairs portals. Cross-shard saves (`Shard_WorldSave`), votes (`Shard_StartVote`), boss kills, and item migrations route through `SHARD_RPC` + `TheWorld.shard` (`shard_*` components). |
| **Rollback & Reset** | `networking.lua:670` (`WorldRollbackFromSim`) | Adds `+1` to `count` automatically if `autosaver:GetTimeSinceLastSave() < 30s` (preventing a rollback right after an autosave from landing on the brand-new snapshot), calls `TheNet:TruncateSnapshots(session_id, -count)`, and triggers `SimReset`. |
| **Slash Commands & Polls** | `usercommands.lua`, `builtinusercommands.lua`, `voteutil.lua` | Commands index by `smallhash(name)` with `SLASH_CMDS_PER_TICK_LIMIT = 10` per user. `getexectype` resolves `ADMIN (3) > MODERATOR (2) > USER (1)` into `ALLOW` (direct `SendSlashCmdToServer`), `VOTE` (`TheNet:StartVote` -> master `worldvoter` -> `VoteUtil` quorum/majority check -> `serverfn`), or `DENY`. Built-ins: `/kick`, `/ban`, `/rollback`, `/regenerate`, `/rescue`, `/roll`, `/stopvote`, `/emote`. |

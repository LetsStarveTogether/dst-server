# Runtime and Engine Services

This directory documents **Layer 1A** of the DST Lua codebase: how the C++ binary boots and resets its two Lua 5.1
VMs, drives the 30 Hz simulation and variable wall-frame loops, persists worlds and snapshots, validates and orders
network RPCs, sandboxes mods, and bridges directly into `dst-server` over `-cloudserver` pipes.

## Subsystem Pages

| Guide | Core Questions Answered | Primary Source Files |
| --- | --- | --- |
| [Dual Lua VMs and Boot Sequence](boot-and-vms.md) | How do `main.lua` and `worldgen_main.lua` differ? What runs during `ModSafeStartup`, `Start()`, `DoResetAction()`, and `PopulateWorld`? | `main.lua`, `mainfunctions.lua`, `gamelogic.lua`, `worldgen_main.lua` |
| [Frame Loop, Schedulers, and OOP Primitives](loop-and-schedulers.md) | What runs vs freezes when `TheNet:IsServerPaused()` is true? Why does `DoTaskInTime(0)` fire on tick `n+1`? How do `Class` setters and `strict.lua` work? | `update.lua`, `scheduler.lua`, `class.lua`, `metaclass.lua`, `strict.lua`, `reload.lua` |
| [C++ Engine Bridges and Save/Load Persistence](engine-and-persistence.md) | Which 42 `entity:Add*()` proxies and C++ singletons exist? How do `SaveGame`, `DataDumper`, `newents` `LoadPostPass`, `ShardIndex` v5, and `savefileupgrades` v5.27 work? | `mainfunctions.lua`, `dumper.lua`, `json.lua`, `shardindex.lua`, `savefileupgrades.lua` |
| [Networking, NetVars, RPCs, Shards, and Voting](networking-and-rpc.md) | What are the 13 `net_*` types? How does `RPC_Timeline` enforce per-tick causality across `WallUpdate` and `StaticUpdate`? How do shards and votes coordinate? | `netvars.lua`, `networkclientrpc.lua`, `networking.lua`, `shardnetworking.lua`, `usercommands.lua` |
| [Mod System, Console Tooling, and `dst-server` Host Bridge](mods-and-host-bridge.md) | How are mods sandboxed and ordered? How does `dst-server` hook `globalvariableoverrides.lua` and multiplex `DST_DRIVER\|`, `DST_CONTROL\|`, `DST_RPC\|`, and `DST_OTEL\|` over FD 3/4? | `mods.lua`, `modindex.lua`, `modutil.lua`, `consolecommands.lua`, `resources/lua/**` |

## Runtime Execution Overview

```mermaid
flowchart LR
    subgraph Cpp["C++ Binary (TheSim / TheNet / TheShard / WorldSim)"]
        BootC["VM Lifecycle & SimReset"]
        TickC["WallUpdate / StaticUpdate / Update / PostUpdate"]
        NetC["NetVars, HandleRPC, Session Snapshots, FD 3/4"]
    end

    subgraph LuaMain["Main Sim VM (MAIN = 1)"]
        Init["main.lua -> ModSafeStartup\nStart() -> gamelogic.lua"]
        Sched["scheduler + staticScheduler\nUpdatingEnts + SGManager + BrainManager"]
        RPCQ["RPC_Queue + RPC_Timeline\nUserCommands + Shard_*"]
        Driver["dst-server Driver\n(globalvariableoverrides -> FD 4)"]
    end

    subgraph LuaWG["Worldgen VM (WORLDGEN_MAIN = 1)"]
        WG["worldgen_main.lua -> forest_map.Generate\nreturns chunked DataDumper savedata"]
    end

    BootC --> Init
    BootC -. "TheSim:GenerateNewWorld" .-> WG
    WG -. "savedata chunks" .-> Init
    TickC --> Sched & RPCQ
    NetC <--> RPCQ & Driver
```

## Quick Verification Commands (`dst-scripts/`)

```sh
# Trace top-level VM startup, reset actions, and world hydration
rg -n "function (ModSafeStartup|Start|SaveGame|SimReset)|local function (DoResetAction|DoInitGame|PopulateWorld)" \
  scripts/main.lua scripts/mainfunctions.lua scripts/gamelogic.lua

# Trace per-frame callbacks and RPC timeline clearing
rg -n "^function (WallUpdate|StaticUpdate|Update|PostUpdate|LongUpdate)|HandleRPCQueue|TickRPCQueue" \
  scripts/update.lua scripts/networkclientrpc.lua
```

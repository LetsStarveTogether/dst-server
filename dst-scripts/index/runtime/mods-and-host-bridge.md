# Mod System, Console Tooling, and `dst-server` Host Bridge

DST supports third-party customization via sandboxed Workshop/local mods (`mods.lua`) and live `c_*` / `d_*` console
execution (`ExecuteConsoleCommand`). By contrast, **`dst-server` intentionally bypasses the mod layer**, injecting
its runtime driver through `globalvariableoverrides.lua` and communicating over Klei's native `-cloudserver` file
descriptors (`FD 3` / `FD 4`).

## Mod Sandbox and Post-Init Lifecycle (`mods.lua`, `modindex.lua`, `modutil.lua`)

- **Discovery & Priority Sort**: `KnownModIndex` evaluates each `modinfo.lua` (`MOD_API_VERSION = 10`) in a minimal
  `{ folder_name, locale, ChooseTranslationTable }` sandbox and applies `../modoverrides.lua`. Enabled mods sort by
  **`tonumber(priority) or 0` descending** (ties broken by folder name), mount via `kleiregistermods` +
  `ManifestManager`, and prepend `scripts/` to `package.path`.
- **Isolated `env` Sandbox**: Each mod runs inside its own `env` table exposing safe standard libs (`pairs`, `math`,
  `table`, `string`, `Class`, `TUNING`, worldgen enums, `modimport`) plus **`GLOBAL = _G`** as an explicit escape
  hatch (preventing accidental globals while `strict.lua` locks `_G`). Uncaught `xpcall` errors trigger
  `ModManager:RemoveBadMod`.

```mermaid
flowchart LR
    WGen["1. modworldgenmain.lua\n(Worldgen VM & Main VM)\nAddTaskSet/Level/Task/RoomPreInit"]
    Main["2. modmain.lua\n(Main VM: ModSafeStartup)\nRegister hooks, assets, RPCs, actions"]
    WGen --> Main
    Main --> PrefReg["3. RegisterPrefabs\nLoads mod PrefabFiles\n+ synthetic MOD_<name> prefab"]
    PrefReg --> GamePost["4. AddGamePostInit\n(Start -> Check_Mods)\nInjects TheFrontEnd & TheSim"]
    RuntimeHooks["5. Entity / Class Creation\nClassPostConstruct / Component / SG / Brain / Prefab"]
    GamePost --> RuntimeHooks
    RuntimeHooks --> SimPost["6. AddSimPostInit\n(DoInitGame after PopulateWorld,\nbefore TheWorld:PostInit)"]
```

## Console & Developer Tooling (`consolecommands.lua`, `debugcommands.lua`)

- **`ExecuteConsoleCommand(fnstr, guid, x, z)` (`mainfunctions.lua:2166`)**: Temporarily binds
  `ThePlayer = Ents[guid]` and `TheInput.overridepos = Vector3(x, 0, z)`, runs `loadstring(fnstr)` inside `pcall`,
  and restores globals. Remote admin execution (`c_remote`) calls `TheNet:SendRemoteExecute(fnstr, x, z)`
  (admin-checked in C++).
- **Taint Tracking**: Most `c_*` helpers call `SuUsed()`, setting `WasSuUsed() == true` and permanently marking
  `save.super = true` on `SaveGame`.
- **Production vs Dev Gate**: `consolecommands.lua` (`c_*`) and `debugtools.lua` always load; `debugcommands.lua`
  (180 `d_*` helpers including `d_createscrapbookdata`) and `debugkeys.lua` load **only** when `CHEATS_ENABLED`
  (`CONFIGURATION ~= "PRODUCTION"`).

## `dst-server` Native Host Integration (`resources/lua/`)

`crates/dst-server/src/scripts.rs` embeds 23 Lua modules into `databundles/scripts.zip` and replaces
`scripts/globalvariableoverrides.lua` (loaded at `main.lua:372`) with `require("dst_server.bootstrap").start()`.
The bundle also connects the two VMs for [seeded regeneration](../world/worldgen-pipeline.md#reproducing-a-world).
Verification and clean script extraction reverse both generation hooks.
The dedicated server runs with `-cloudserver` over three pipes:

- **FD 3 (Agent -> Lua)**: Native `-cloudserver` reads atomic `<= 4096` -byte lines and invokes
  `ExecuteConsoleCommand(line)`. `dst_server/rpc.lua` intercepts `"DST_RPC|"` lines and immediately restores
  `print = ordinary_print` so normal game logs stay on stdout instead of polluting FD 4.
- **FD 4 (Lua -> Agent)**: Written explicitly via `TheSim:LuaPrintRemote(line .. "\n")` using strict RFC 8259 JSON
  (`dst_server/wire.lua`) across four framed channels: `DST_DRIVER|`, `DST_CONTROL|`, `DST_RPC|`
  (two-phase `accepted` and `result`), and `DST_OTEL|`.
- **FD 5**: Native C++ cloudserver lifecycle pipe.

```mermaid
sequenceDiagram
    participant Boot as main.lua:372 / bootstrap.lua
    participant Gate as recovery.lua & load_observer.lua
    participant World as TheWorld (dst_server_runtime)
    participant Pipe as FD 3 / FD 4 (-cloudserver)

    Boot->>Gate: Gate ShardIndex.Load & StartDedicatedServer; hook SpawnPrefabFromSim
    Boot->>Boot: Read ../dst_server_driver.json (capture generation = GetNumLaunches())
    alt Recovery Mode (catalog / apply)
        Gate->>Pipe: ListSnapshots / TruncateSnapshots -> DST_CONTROL|recovery_* -> Shutdown()
    else Normal Room Startup
        Gate->>Pipe: Wrap GetSaveDataFile upvalue -> DST_CONTROL|world_load_*
        World->>World: SpawnPrefabFromSim(TheWorld) -> AddComponent('dst_server_runtime')
        World->>World: Phase 1 (spawn): install telemetry & pause/auth/join hooks
        World->>Pipe: Phase 2 (TheWorld:PostInit): install voting -> DST_DRIVER|{health}
        Pipe->>World: FD 3: DST_RPC|<json> -> optimistic session/generation/GUID checks
        World-->>Pipe: FD 4: DST_RPC|accepted + DST_RPC|result & bounded DST_OTEL| events
    end
```

| `resources/lua/` Module Group | Files | DST Globals & Hooks Used |
| --- | --- | --- |
| Bootstrap, Wire & RPC | `dst_server.lua`, `bootstrap.lua`, `wire.lua`, `rpc.lua`, `state.lua`, `values.lua`, `components/dst_server_runtime.lua` | `globalvariableoverrides`, `SpawnPrefabFromSim`, `ExecuteConsoleCommand`, `TheSim:LuaPrintRemote`, `GetNumLaunches` |
| Pre-World Recovery & Load | `recovery.lua`, `load_observer.lua` | `ShardIndex.Load`/`CheckWorldFile`/`GetSaveDataFile` (via `debug.setupvalue`), `TheNet:ListSnapshots`/`TruncateSnapshots` |
| Room Control & Queries | `commands.lua`, `console.lua`, `world_queries.lua`, `player_queries.lua`, `player_values.lua`, `voting.lua` | `TheWorld.state`, `AllPlayers`, `TheNet`, `TheShard`, `KnownModIndex`, `worldvoter`, `c_save`/`c_rollback`/`c_regenerateshard` |
| Telemetry & Presence | `telemetry.lua`, `connections.lua`, `world_events.lua`, `player_events.lua`, `message_events.lua`, `vote_events.lua`, `gameplay_events.lua`, `gameplay_actions.lua` | `DoStaticTaskInTime` ring-buffer drain (4/tick, cap 128), `OnSimPaused`, `Networking_Say`, `entity_death`, `WatchWorldState`, 16 `ACTIONS[id].fn` wrappers |

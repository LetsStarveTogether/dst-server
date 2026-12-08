# Dual Lua VMs and Boot Sequence

DST executes Lua inside **two isolated Lua 5.1 VM types** managed by the C++ engine (`TheSim` vs `WorldSim`). Every
world load, regeneration, rollback, or cross-shard migration destroys and recreates the Main Sim VM via
`SimReset(instanceparameters)`.

## Dual-VM Comparison Matrix

| Property | Main Sim VM (`scripts/main.lua`) | Isolated Worldgen VM (`scripts/worldgen_main.lua`) |
| --- | --- | --- |
| Global Marker | `MAIN = 1` | `WORLDGEN_MAIN = 1` |
| C++ Engine Singletons | `TheSim`, `TheNet`, `TheShard`, `TheSystemService`, `TheInputProxy` | `WorldSim` only (`TheSim` and `TheNet` are absent) |
| Clock / Tick Functions | Live 30 Hz `GetTick()`, `GetTime()`, `GetStaticTick()` | Stubbed to `0` (`GetTick() -> 0`, `GetTime() -> 0`) |
| Mod Entrypoint Run | `modworldgenmain.lua`**then** `modmain.lua` | `modworldgenmain.lua` only (`ModManager:LoadMods(true)`) |
| Output / Termination | Interactive frame loop (`Update` / `WallUpdate`) until `SimReset` or `Quit` | Evaluates `return LoadParametersAndGenerate(false)` and exits |
| State Handoff | `TheSim:SetInstanceParameters(json.encode(Settings))` across `SimReset` | `GEN_PARAMETERS` + `GEN_MODDATA` JSON in -> `DataDumper` strings out |

## End-to-End Boot Pipeline (`main.lua` -> `Start` -> `ActivateWorld`)

```mermaid
flowchart TD
    Engine["C++ Engine Spawns Main VM\npasses json_settings"]
    Loader["main.lua: package.loaders[2] = loadfn\nstrict.lua + core requires"]
    Engine --> Loader
    Loader --> Hook["main.lua:372\nrequire('globalvariableoverrides')\n(dst-server bootstrap hook)"]
    Hook --> ModGate{"MODS_ENABLED?"}
    ModGate -->|No| Safe["ModSafeStartup()"]
    ModGate -->|Yes| ModIdx["KnownModIndex:Load\n-> BeginStartupSequence (boot_modindex)"]
    ModIdx --> Safe
    GInit["ModManager:LoadMods + TranslateStringTable\nTheCamera + TheGlobalInstance\nGlobalInit() when RUN_GLOBAL_INIT"]
    Safe --> GInit
    EngineStart["C++ Invokes Start()"]
    FE["TheFrontEnd = FrontEnd()\nShowPendingGlobalError()\nrequire('gamelogic')"]
    EngineStart --> FE
    FE --> Chain["Async Persistence Chain:\nProfile -> SaveGameIndex\n-> ShardSaveGameIndex -> ShardGameIndex"]
    Chain --> Ready["OnFilesLoaded -> UpdateGamePurchasedState\n-> DoResetAction()"]
    Ready --> Branch{"Settings.reset_action"}
    Branch -->|"nil / LOAD_FRONTEND"| Menu["LoadAssets('FRONTEND')\nPush MainScreen"]
    Branch -->|"LOAD_SLOT"| Slot{"ShardGameIndex\nempty / missing?"}
    Slot -->|Yes| Gen["WorldGenScreen -> TheSim:GenerateNewWorld\n(spawns worldgen_main.lua VM)"]
    Slot -->|No| Load["ShardGameIndex:GetSaveData\n-> UpgradeSaveFile (v5.27)"]
    Branch -->|"LOAD_FILE (Client)"| ClientMap["DoLoadWorldFile(server_temp/server_save)"]
    Branch -->|"JOIN_SERVER"| Migrate["TheNet:StartClient (shard migration)"]
    Gen & Load & ClientMap --> Init["LoadAssets('BACKEND') -> DoInitGame()\nPopulateWorld -> SimPostInit -> TheWorld:PostInit"]
    Init --> Pause["SetPause(true, 'InitGame')\nTheNet:DoneLoadingMap()"]
    Active["ActivateWorld(): SetPause(false)\nTheMixer:PushMix('normal')"]
    Pause -->|"Local playeractivated\nor Dedicated server unpause"| Active
```

## Key Boot Mechanics and Boundaries

| Stage | Anchor (`scripts/...`) | Critical Behavior & Edge Cases |
| --- | --- | --- |
| **Virtual File Loader** | `main.lua:120` (`loadfn`) | Installed at `package.loaders[2]`. Normalizes `.` and `\`, extracts workshop manifest folders from `MODS_ROOT`, calls C++ `kleiloadlua`, and records mtimes in `RequiredFilesForReload`. |
| **Crash-Safe Mod Gate** | `modindex.lua:194` (`BeginStartupSequence`) | On clients/listen hosts, writes `"loading"` to `boot_modindex` (cleared to `"done"` in `Start()` -> `Check_Mods()`). If the previous launch crashed mid-boot, automatically disables all mods (`badload = true`). Dedicated servers skip this and apply `modoverrides.lua` directly. |
| **First-Launch Guard** | `mainfunctions.lua:1417` (`GlobalInit`) | `RUN_GLOBAL_INIT` is `true`**only** when `TheSim:GetNumLaunches() == 1`, loading `global` prefabs and fonts once per OS process across subsequent `SimReset` calls. |
| **Dedicated Server Loopback** | `gamelogic.lua:1313`, `networking.lua:849` | Boot 1 starts with `reset_action == nil`. Offline dedicated clusters immediately call `StartDedicatedServer()` (online clusters wait for C++ token auth), which calls `TheNet:StartServer`, initializes `ShardGameIndex`, and triggers `SimReset({ reset_action = RESET_ACTION.LOAD_SLOT })` into Boot 2. |
| **`DoResetAction` Routing** | `gamelogic.lua:1194` (`RESET_ACTION`) | Dispatches `LOAD_FRONTEND` (`0`), `LOAD_SLOT` (`1`), `LOAD_FILE` (`2`, client loading stripped `server_temp/server_save`), `DO_DEMO` (`3`), and `JOIN_SERVER` (`4`, cross-shard client migration). |
| **World Hydration Order** | `gamelogic.lua:392` (`DoInitGame` / `PopulateWorld`) | Sets `POPULATING = true` -> runs `WorldSettings_Overrides.Pre` -> spawns `TheWorld` (`forest`/`cave`) -> loads tile/node grids + `DoRetrofitting` + `AddWorldEntities` -> builds tile physics/nav -> spawns `TheWorld.net` & `TheWorld.shard` (server) -> runs `WorldSettings_Overrides.Post` -> spawns all `savedata.ents` (`Pass 1`) -> `walkableplatformmanager:PostUpdate(0)` -> `LoadPostPass(newents)` (`Pass 2`) -> `scenariorunner:Run()` -> `POPULATING = false` -> `ModManager:SimPostInit` -> `TheWorld:PostInit()`. |
| **Offline Player Snapshot Carryover** | `gamelogic.lua:857` | On server load, temporarily restores every `userid` in `savedata.snapshot.players` with `is_snapshot_user_session = true`, increments the snapshot counter (`TheNet:IncrementSnapshot()`), re-serializes each user session, and removes the temporary entities so offline players persist into the new snapshot number. |

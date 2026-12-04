# C++ Engine Bridges and Save/Load Persistence

Lua owns gameplay rules, prefabs, AI, UI, and worldgen orchestration, while the closed-source C++ binary owns entity
transforms/physics, spatial broadphase, rendering/FMOD audio, network bitstreams, and snapshot disk I/O.

## C++ Engine Singletons Exposed to Lua

| C++ Global | Scope | Core Responsibilities & High-Traffic Methods |
| --- | --- | --- |
| `TheSim` | Main VM | Entity allocation (`CreateEntity`), spatial queries (`FindEntities`, `CountEntities`), prefab/asset loading (`RegisterPrefab`, `LoadPrefabs`), persistent files (`GetPersistentString`, `SetPersistentString`), zip/base64 (`ZipAndEncodeString`), `GenerateNewWorld`, `Reset`, `LuaPrintRemote` (FD 4 IPC), and fast `SaveString` serialization buffers. |
| `TheNet` | Main VM | Topology predicates (`GetIsServer`, `GetIsClient`, `GetIsMasterSimulation`, `IsDedicated`), server pause (`IsServerPaused`, `SetServerPaused`), session/snapshot files (`BeginSession`, `SerializeWorldSession`, `SerializeUserSession`, `ListSnapshots`, `TruncateSnapshots`, `IncrementSnapshot`), RPC wire calls (`SendRPCToServer`/`Client`/`Shard`), moderation (`Kick`, `Ban`, `BanForTime`), and voting/chat. |
| `TheShard` | Main VM | Multi-shard cluster bridge: `GetShardId()`, `IsMaster()`, `IsSecondary()`, `IsMigrating(userid)`, `StartMigration(userid, worldid)`. |
| `WorldSim` | Worldgen VM | Offline Voronoi/spring solver, tilemap baker, island connectivity enforcer, road drawer, cellular automata (`RunCA`), maze carver (`RunMaze`), and `GetEncodedMap`. |
| `TheInventory` / `TheItems` | Main VM | Klei account cosmetics, `CheckClientOwnership(userid, skin)`, barter/spool APIs, and cloud KV sync (cookbook, plant registry, scrapbook partitions, skilltrees, `GenericKV`). |
| `TheInputProxy` / `TheSystemService` | Main VM | Raw device/cursor bindings (`TheInputProxy`), storage readiness, focus, and loading stall guard (`TheSystemService:SetStalling`). |
| `TileGroupManager` / `ManifestManager` | Both / Main | Native tile-group bitsets (`tilegroups.lua`) and Workshop mod asset manifest mounting. |

## The 42 Native C++ Entity Proxies (`inst.entity:Add*()`)

Calling `inst.entity:Add<Proxy>()` attaches a C++ component and binds it onto the `EntityScript` wrapper
(`inst.<Proxy>`):

| Subsystem | Native `entity:Add*()` Proxies | Notes |
| --- | --- | --- |
| Spatial & Physics (5) | `Transform`, `UITransform`, `Physics`, `PhysicsWaker`, `Follower` | `scripts/physics.lua` extends `Physics` with collision callbacks and mask batching. |
| World Terrain & Nav (4) | `Map`, `Pathfinder`, `GroundCreep`, `GroundCreepEntity` | `scripts/components/map.lua` injects Lua methods directly onto `getmetatable(TheWorld.Map).__index`. |
| Render, Audio & FX (9) | `AnimState`, `SoundEmitter`, `Light`, `LightWatcher`, `DynamicShadow`, `VFXEffect`, `Label`, `DebugRender`, `WaveComponent` | `LightWatcher` drives Charlie (`grue`) darkness detection and `AvoidLight` AI. |
| Minimap & Fog (3) | `MiniMap`, `MiniMapEntity`, `MapExplorer` | `MapExplorer` lives on `player_classified` to persist per-player fog-of-war bitmasks. |
| Network & Culling (5) | `Network`, `ShardNetwork`, `ShardClient`, `ClientSleepable`, `ServerNonSleepable` | `entityscript.lua:174` wraps `AddNetwork()` to auto-attach `inst.actionreplica` netvars. |
| Global Managers (6) | `ShadowManager`, `RoadManager`, `EnvelopeManager`, `PostProcessor`, `FontManager`, `MapLayerManager` | Attached once to `TheGlobalInstance.entity` during `ModSafeStartup()`. |
| UI & Platform (10) | `TextWidget`, `TextEditWidget`, `Image`, `ImageWidget`, `NineSlice`, `VideoWidget`, `AccountManager`, `GraphicsOptions`, `TwitchOptions` | Low-level primitives wrapped by `scripts/widgets/*.lua` and `TheFrontEnd.gameinterface`. |

## World Save, Snapshot, and Two-Pass Load Pipeline

```mermaid
sequenceDiagram
    participant Sim as Ents & TheWorld
    participant Save as SaveGame (mainfunctions.lua)
    participant Dump as DataDumper (C++ SaveString)
    participant Net as TheNet Session Store
    participant Load as PopulateWorld (gamelogic.lua)

    Save->>Sim: Harvest root Ents (persists & Transform & parent==nil)
    Sim-->>Save: record, refs = ent:GetSaveRecord() (cmp:OnSave)
    Save->>Save: Bind saved_ents[guid].id = guid ONLY for referenced GUIDs
    Save->>Net: SerializeUserSession(player) for live AllPlayers
    Save->>Dump: Chunk-dump map, meta, world_network, shard_network, ents[prefab]
    Dump->>Net: SerializeWorldSession + .meta sidecar -> IncrementSnapshot()
    Note over Net,Load: On Load / Rollback / Recovery
    Net-->>Load: GetSaveData -> RunInSandbox -> UpgradeSaveFile (v5.27)
    Load->>Load: Spawn TheWorld -> DoRetrofitting -> TheWorld.net & shard
    Load->>Sim: Pass 1: SpawnSaveRecord -> newents[old_id] = inst -> OnPreLoad / OnLoad
    Load->>Sim: walkableplatformmanager:PostUpdate(0)
    Load->>Sim: Pass 2: cmp:LoadPostPass(newents, data) reconnects cross-entity refs
    Load->>Sim: scenariorunner:Run() -> ModManager:SimPostInit -> TheWorld:PostInit()
```

## Persistence Formats, Indexes, and Serialization Quirks

| Module | File / Key | Format & Critical Implementation Quirks |
| --- | --- | --- |
| `scripts/dumper.lua` | `DataDumper` | Emits executable Lua `"return {...}"` strings. In `fastmode` (`BRANCH ~= "dev"`), streams directly into C++ `TheSim` / `WorldSim` `SaveString` buffers to avoid Lua GC churn; `SaveGame` scans output for `=nan` / `=inf` corruption. Loaded safely via `RunInSandbox` (rejects `\27` bytecode). |
| `scripts/json.lua` | `json.*` | Modified JSON4Lua. **Two sharp edges**: (1) `json.encode` escapes `'` as `\'` (**invalid RFC 8259 JSON**; use `json.encode_compliant` for strict parsers); (2) `json.decode` evaluates string/number literals via `loadstring("return " .. sub)()` (`dst-server` therefore uses its own strict codec in `dst_server/wire.lua`). |
| `scripts/shardindex.lua` | `save/shardindex` | Active **v5** per-shard config & session pointer (`world.options`, `server`, `session_id`, `enabled_mods`). Merges `../leveldataoverride.lua` or `../worldgenoverride.lua` in `SetServerShardData`. |
| `scripts/shardsaveindex.lua` | `shardsaveindex` | Multi-slot frontend cluster registry (**v1**); reads `.meta` sidecars (`clock`, `seasons`) for fast slot previews without parsing full 10+ MiB world files. (`saveindex.lua` v4 is read-only legacy.) |
| `scripts/savefileupgrades.lua` | `VERSION = 5.27` | Ordered migration array executed in `DoLoadWorld` when `savedata.meta.saveversion < upgrade.version`; mutates `savedata` or sets `retrofit_*` flags consumed by `map/retrofit_savedata.lua`. |

# Live World State, Caves, Ocean, Rifts, and Virtual Rooms

At runtime, each shard splits world management across **three cooperating entities** so local server managers,
client-replicated environmental netvars, and inter-shard synchronization stay cleanly isolated.

## Three-Entity Shard Architecture (`forest` Vs `cave`)

| Entity / Role | Base Components (`world.lua` / `world_network.lua`) | Forest-Specific (`forest*.lua`) | Cave-Specific (`cave*.lua`) | Shared on Both (`forest` + `cave`) |
| --- | --- | --- | --- | --- |
| **`TheWorld`** *(Common + Client)* | C++ `Map`, `Pathfinder`, `GroundCreep`; Lua `worldsettings`, `worldstate`, `walkableplatformmanager`, `waterphysics`, `oceancolor` | C++ `WaveComponent`, `wavemanager`, `moonstormlightningmanager` | `UndergroundFadeHeight(5)`, `grottowaterfallsoundcontroller` (`"cave"` reverb) | `ambientlighting`, `dynamicmusic`, `ambientsound`, `dsp`, `colourcube`, `hallucinations` |
| **`TheWorld`** *(`ismastersim`)* | `undertile`, `worldsettingstimer`, `farming_manager`, `dockmanager`, `playerspawner`, `virtualroommanager`, `worldstaticlayouts`, `stalkermanager`, `charlie_tracker`, `uniqueprefabids` | Seasonal giants (`deerclops`/`bearger`/`moose`), `frograin`, `wildfires`, `worldwind`, `sandstorms`, `worldmeteorshower`, `moonstormmanager`, `oceanicemanager`, `piratespawner`, `crabkingspawner`, `sharkboimanager`, `wagpunk_manager`, `lunaralterguardianspawner`, `lunarriftmutationsmanager` | `toadstoolspawner`, `acidbatwavemanager`, `caveins`, `daywalkerspawner`, `archivemanager`, `miasmamanager`, `shadowthrallmanager`, `shadowparasitemanager`, `gelblobspawner`, `ruinsshadelingspawner`, `rockybossspawner`, `atriumritualorgantracker` (+ registers `VAULT` VRS layout) | `hounded` (hounds vs worms), `kramped`, `regrowthmanager`, `desolationspawner`, `riftspawner`, `shadowthrall_mimics`, `mermkingmanager`, `rabbitkingmanager`, `brightmarespawner`, `shadowcreaturespawner` |
| **`TheWorld.net`** *(Networked)* | `ShardClient`, `Network`; `shardstate`, `autosaver`, `clock`, `worldtemperature`, `seasons`, `worldreset`, `worldvoter` | `weather`, `moonstorms`, `sharkboimanagerhelper`, `wagpunk_floor_helper`, `lunarhailbirdsoundmanager` | `caveweather`, `quaker`, `nightmareclock`, `fumarolelocaltemperature` (+ dampened `CAVES_TEMP_MULT`) | — |
| **`TheWorld.shard`** *(Server-only)* | `ShardNetwork`; 11 `shard_*` sync components (`clock`, `seasons`, `sinkholes`, `players`, `worldreset`, `worldvoter`, `autosaver`, `daywalkerspawner`, `mermkingwatcher`, `wagbossinfo`, `charlieinfo`) | — | — | Identical on every server shard |

## Cycles, Weather, Ocean Grids, Ruins Reset, and Rifts

| Subsystem | Authoritative Components | Core Runtime Mechanics |
| --- | --- | --- |
| **Clock, Moon & Nightmare Cycle** | `clock`, `nightmareclock`, `seasons`, `worldstate` | 16x30s segments (`480s` day), 20-day moon cycle, sinusoidal seasonal segment interpolation; Master pushes `master_clockupdate`/`seasonsupdate` -> `shard_*` -> Caves (`TheWorld.state.phase` stays `"night"` in Caves while `cavephase` tracks surface light). Caves run an independent 4-phase `nightmareclock` (`calm -> warn -> wild -> dawn`, locked `"wild"` when `atrium_gate` holds `atrium_key`). |
| **Surface Weather & Lunar Hail** | `weather`, `worldtemperature`, `worldwind` | Accumulates `_moisture` up to `_moistureceil` then precipitates; toggles snow/puddle overlays; resolves lightning strikes (`lightningblocker -> lightningrod -> lightningtarget`). When `riftspawner:IsLunarPortalActive()`, charges `_lunarhaillevel` to trigger **`lunarhail`** episodes. |
| **Cave Acid Rain, Bat Waves & Quakes** | `caveweather`, `acidlevel`, `acidbatwavemanager`, `quaker`, `caveins` | When `riftspawner:IsShadowPortalActive()`, cave precipitation becomes **`acidrain`** (suppressed inside Vault/Charlie Arena/`lunacyarea`/`nocavein`), corroding `waterproofer` gear, rotting wet items, and spawning `nitre`-scaled **`acidbatwavemanager`** waves (+ bat boss). `quaker` drops weighted mineral/critter debris (accelerated by explosions; drops destructive `cavein_boulder`s during shadow rifts); `caveins` relays surface Antlion punishment via `shard_sinkholes`. |
| **Ocean Platforms, Ice & Dock BFS** | `walkableplatformmanager`, `oceanicemanager`, `dockmanager` | `walkableplatformmanager` assigns **monotonic never-recycled `uid`s** to boats. `oceanicemanager` and `dockmanager` track temporary tiles in `DataGrid`s backed by `undertile`: breaking a `MONKEY_DOCK` tile runs an **8-neighbor root-connectivity BFS** (`bfs_for_root`), cascading delayed collapse across all dock tiles severed from permanent land! |
| **Ruins Reset & Rifts** | `atrium_gate`, `ruinsrespawner`, `riftspawner` | Slaying `stalker_atrium` destabilizes `atrium_gate`, pushing **`"resetruins"`** (and **`"resetvault"`** if Charlie was defeated) so `*_ruinsrespawner_inst` entities respawn statues/clockworks/`minotaur` and refill `minotaurchest`/`pandoraschest`. `riftspawner` opens Surface Lunar Rifts (after Celestial Champion) and Cave Shadow Rifts (after Fuelweaver) up to `MAXIMUM_RIFTS_COUNT` (>=15 tiles apart). |

## Virtual Rooms: Ancient Vault & Charlie Boss Arena (`virtualroommanager`, `virtualroomset`)

Virtual Rooms multiplex multiple floor-tile layouts and serialized entity sets onto **one fixed tile bounding box**
in the Cave map without expanding map dimensions:

```mermaid
flowchart LR
    Vote["Unanimous Party Vote\nVirtualRoomTeleporter\n(100% of players in VRS)"]
    Unload["Unload Current Room\n_SKIP (outside) | _KEEP (players/pets/irreplaceable)\n_SAVE -> GetSaveRecord() into roomsavedata[room]"]
    Vote --> Unload
    Batch["Batch Floor Tile Swap\nMap:SetInstantPhysicsRebuild(false)\nApplyFloorTileBatch() (1 physics rebuild)"]
    Unload --> Batch
    Batch --> Hydrate["Hydrate Target Room\nSpawnSaveRecord + LoadPostPass\nentity:LongUpdate(elapsed_dt)!"]
```

| `VIRTUALROOMSETS` ID | Tile Box | Placement & Multiplexed Gameplay |
| --- | :---: | --- |
| **`LOBBYVAULT`** & **`VAULT`** | `8x8` / `11x11` | Stamped into Cave void near `archive_portal`. **`VAULT`** multiplexes **19 shuffled rooms** (`vaultroom_defs.lua`: `mask1`, `hall*`, `lore*`, `puzzle1/2`, `fountain1/2`, `key1` yielding `vault_key`). Resets to `mask1` when empty; blocks quakes, acid rain, and external teleports. When 0 players are online on the shard, `VirtualRoomManager` background-rotates inactive rooms every 10s so stored entities tick periodically. |
| **`ATRIUM`** | `21x21` | Centered on `atrium_gate`. Stays in `VIRTUALROOMLOBBY` until `vault_key` + `atrium_key` + 3 ritual items summon Charlie (`"ms_charliearena_morphatrium"`), morphing in-place into virtual room **`"boss1"`**: snapshots normal Atrium props, carves the `21x21` box to void around a `7x7` `BRICK_GLOW` (Phase 2 `9x9`) arena for `charlie_boss_trial` / Shrouden, suppresses cave weather/quakes/worms, and restores the original Atrium on exit. |

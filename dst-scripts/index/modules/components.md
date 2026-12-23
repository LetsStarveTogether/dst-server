# Components Module Map

`scripts/components/` contains **836 `.lua` files** (~163k lines): **817 primary component modules**
(`inst.components.<name>`) and **19 network replica modules** (`inst.replica.<name>`, `*_replica.lua`).

- **Authority rule**: Master-simulation components live in `inst.components.*` (`TheWorld.ismastersim == true`).
  Clients only instantiate `*_replica.lua` projections (plus a small set of local presentation/input components such
  as `playercontroller`, `playeractionpicker`, `talker`, `playervision`, `uianim`, `ambientsound`, and predicted
  `locomotor` /`embarker`).
- **Action bridge**: **221** component names register client/server action collectors in
  `scripts/componentactions.lua` via replicated byte IDs (`inst.actioncomponents`).

## Lifecycle Hook Coverage Across 817 Primary Components

| Lifecycle Method | Implementing Components | When Invoked |
| --- | ---: | --- |
| `:OnSave()` | 295 | `EntityScript:GetPersistData()` during `SaveGame` or Virtual Room unload. |
| `:GetDebugString()` | 289 | Debug overlay / `DumpEntity` inspection. |
| `:OnRemoveFromEntity()` | 290 | `EntityScript:RemoveComponent(name)` (component detached while entity lives). |
| `:OnLoad(data, newents)` | 265 | Pass 1 of `SpawnSaveRecord` -> `SetPersistData` (`OnPreLoad` -> `cmp:OnLoad` -> `inst:OnLoad`). |
| `:OnUpdate(dt)` | 176 | Sim-tick update loop in `Update(dt)` after `inst:StartUpdatingComponent(self)`. |
| `:LoadPostPass(newents, data)` | 82 | Pass 2 after **all** saved entities exist in `newents`, reconnecting cross-entity GUIDs. |
| `:OnRemoveEntity()` | 61 | `EntityScript:Remove()` when the owning entity itself is destroyed. |
| `:LongUpdate(dt)` | 51 | Time-skip catch-up (`c_skip`, sleeping, cave/surface inactive time, Virtual Room reload). |

## Complete Taxonomy of All 836 Component Files

Every file in `scripts/components/` belongs to exactly one of the 14 functional domains below
(`19 + 21 + 65 + 76 + 56 + 66 + 83 + 75 + 88 + 57 + 74 + 59 + 77 + 20 = 836`).

| # | Domain | Files | Naming Patterns | Core & Representative Modules |
| ---: | --- | ---: | --- | --- |
| 1 | Network Replicas | 19 | `*_replica.lua` | `inventory_replica`, `inventoryitem_replica`, `container_replica`, `combat_replica`, `builder_replica`, `health_replica`, `sanity_replica` |
| 2 | Multi-Shard, Migration & Session | 21 | `shard_*.lua`, `*migrator*`, `worldvoter`/`reset` | `shard_clock`, `shard_seasons`, `shard_players`, `shard_sinkholes`, `shardstate`, `shardtransactionsteps`, `worldmigrator`, `autosaver`, `worldreset`, `worldvoter` |
| 3 | World State, Weather & Topology | 65 | `world*.lua`, `*weather.lua`, `*storms*`, `area*` | `worldstate`, `clock`, `nightmareclock`, `seasons`, `weather`, `caveweather`, `worldtemperature`, `map`, `undertile`, `dockmanager`, `oceanicemanager`, `virtualroommanager`, `virtualroomset`, `quaker`, `caveins`, `regrowthmanager` |
| 4 | Spawners & Encounter Directors | 76 | `*spawner.lua`, `*manager.lua`, `*tracker.lua` | `spawner`, `childspawner`, `periodicspawner`, `playerspawner`, `hounded`, `hunter`, `kramped`, `riftspawner`, `beargerspawner`, `deerclopsspawner`, `stalkermanager`, `shadowthrallmanager`, `lunarriftmutationsmanager`, `corpsepersistmanager` |
| 5 | Combat, Weapons, Armor & Planar | 56 | `aoe*.lua`, `damage*`, `planar*`, `*weapon*` | `combat`, `weapon`, `armor`, `projectile`, `complexprojectile`, `planardamage`, `planardefense`, `planarentity`, `spdamageutil`, `damagetypebonus`, `damagetyperesist`, `aoetargeting`, `aoeweapon_leap`/`_lunge`, `explosive`, `freezable`, `grogginess`, `sleeper` |
| 6 | Vitals, Afflictions, Fire & Spoilage | 66 | `*moisture*`, `*watcher.lua`, `*aura*`, `perish*` | `health`, `hunger`, `sanity`, `sanityaura`, `temperature`, `heater`, `insulator`, `moisture`, `waterproofer`, `sheltered`, `acidlevel`, `stormwatcher`, `grue`, `drownable`, `oldager`, `debuffable`, `luckuser`, `attuner`, `hauntable`, `burnable`, `propagator`, `perishable`, `preserver` |
| 7 | Inventory, Containers & Durability | 83 | `inventory*`, `container*`, `fuel*`, `*repair*` | `inventory`, `container`, `container_proxy`, `inventoryitem`, `stackable`, `equippable`, `setbonus`, `finiteuses`, `fueled`, `fuel`, `rechargeable`, `cooldown`, `forgerepairable`, `repairable`, `bundlemaker`, `unwrappable`, `pocketwatch`, `floater`, `socketable`, `itemmimic`, `book` |
| 8 | Crafting, Work, Structures & Tech | 75 | `construction*`, `work*`, `*terraformer*` | `builder`, `prototyper`, `craftingstation`, `constructionsite`, `placer`, `deployable`, `workable`, `worker`, `tool`, `terraformer`, `machine`, `activatable`, `portablestructure`, `upgradeable`, `channelable`, `circuitnode`, `teleporter`, `wardrobe`, `writeable`, `trap` |
| 9 | Farming, Flora, Cooking & Husbandry | 88 | `farm*.lua`, `plant*`, `oceanfishing*`, `herd*` | `farming_manager`, `farmplantstress`, `farmplanttendable`, `plantable`, `pickable`, `growable`, `harvestable`, `fertilizable`, `witherable`, `edible`, `eater`, `cookable`, `stewer`, `dryer`, `fishingrod`, `oceanfishingrod`, `oceanfishable`, `leader`, `follower`, `petleash`, `domesticatable`, `rideable`, `rider`, `saddler`, `herd` |
| 10 | Locomotion, Boats & Platform Physics | 57 | `boat*.lua`, `walkableplatform*`, `*physics*` | `locomotor`, `iceskater`, `embarker`, `amphibiouscreature`, `carefulwalker`, `strafer`, `walkableplatform`, `walkableplatformmanager`, `walkableplatformplayer`, `boatphysics`, `boatdrag`, `hullhealth`, `boatleak`, `mast`, `anchor`, `steeringwheel`, `oar`, `walkingplank`, `boatcannon`, `winch` |
| 11 | Player Control, Perks & Progression | 74 | `player*.lua`, `wx78_*`, `spell*`, `were*` | `playercontroller`, `playeractionpicker`, `playerspeedmult`, `skilltreeupdater`, `scrapbookable`, `inspectable`, `skinner`, `wisecracker`, `mightiness`, `upgrademoduleowner`, `wx78_shield`, `wereness`, `ghostlybond`, `singinginspiration`, `magician`, `spellbook`, `spellcaster`, `wobycourier` |
| 12 | Client Visuals, Audio, Camera & FX | 59 | `*fade*`, `colour*`, `*tweener.lua`, `*talker*` | `focalpoint`, `camerafade`, `fader`, `hudindicatablemanager`, `uianim`, `ambientlighting`, `colourcube`, `colourtweener`, `bloomer`, `highlight`, `oceancolor`, `emitter`, `ambientsound`, `dynamicmusic`, `dsp`, `playervision`, `talker`, `npc_talker` |
| 13 | Events, Minigames, Stage & Economy | 77 | `yot*_*`, `carnival*`, `quagmire_*`, `lavaarena*` | `lootdropper`, `deathloothandler`, `trader`, `tradable`, `questowner`, `minigame`, `stageactor`, `stageactingprop`, `playbill`, `wintersfeasttable`, `halloweenmoonmutable`, `carnivalevent`, `yotb_stagemanager`, `yotc_racecompetitor`, `boatrace_proximitychecker` |
| 14 | Entity Utilities, Timers & Trackers | 20 | `*tracker.lua`, `saved*`, `unique*`, `*locations*` | `timer`, `worldsettingstimer`, `entitytracker`, `uniqueid`, `uniqueprefabids`, `named`, `savedrotation`, `savedscale`, `scenariorunner`, `updatelooper`, `knownlocations`, `homeseeker`, `playerprox`, `vanish_on_sleep`, `counter` |

## Complete Network Replica Directory (All 19 `*_replica.lua` Modules)

Declared in `REPLICATABLE_COMPONENTS` (`scripts/entityreplica.lua`) and gated on clients by C++ tag `"_" .. name`
(see [Replication and Classifieds](../entities/replication-and-classifieds.md)).

| # | Replica Module | Public NetVars on `inst.GUID` | Target-Scoped `*_classified` Backing | Client Consumers |
| ---: | --- | --- | --- | --- |
| 1 | `builder_replica.lua` | None | `player_classified` | `CraftingMenuHUD`, `DoRecipeClick`, `PlayerController` |
| 2 | `combat_replica.lua` | `_target`, `_ispanic`, `_attackrange` | `player_classified` | `PlayerActionPicker`, `SGwilson_client`, ally checks |
| 3 | `constructionsite_replica.lua` | `_enabled` | `constructionsite_classified` | Construction slot UI widget |
| 4 | `container_replica.lua` | `_cannotbeopened`, `_skipopensnd`, `_skipclosesnd` | `container_classified` (+ `container_opener`) | `ContainerWidget`, `PlayerHud:OpenContainer` |
| 5 | `equippable_replica.lua` | `_equipslot`, `_preventunequipping` | Reads `inventoryitem_classified` | `EquipSlot`, character restriction checks |
| 6 | `fishingrod_replica.lua` | `_target`, `_hashookedfish`, `_hascaughtfish` | None | Pond `FISH` vs `REEL` action picker |
| 7 | `follower_replica.lua` | `_leader`, `_itemowner` | None | Pet ownership & combat `IsAlly` checks |
| 8 | `health_replica.lua` | Uses C++ tags (`isdead`, `cannotheal`) | `player_classified` | `HealthBadge`, `IsEntityDead` |
| 9 | `hunger_replica.lua` | None | `player_classified` / `pet_hunger_classified` | `HungerBadge`, `PetHungerBadge` |
| 10 | `inventory_replica.lua` | None | `inventory_classified` | `InventoryBar`, cursor active item, action filters |
| 11 | `inventoryitem_replica.lua` | `_cannotbepickedup`, `_iswet`, `_isacidsizzling`, `_grabbableoverridetag` | `inventoryitem_classified` | `ItemTile`, `Deployable` placer, `HoverText` |
| 12 | `moisture_replica.lua` | `_iswet` | `player_classified` (for player HUD) | Wet item tint/tooltip, electric/slip checks |
| 13 | `named_replica.lua` | `_name`, `_author_netid` | None | Custom entity display names + word filter |
| 14 | `oceanfishingrod_replica.lua` | `_target`, `_line_tension`, `_max_cast_dist` | None | Ocean fishing cast/reel action picker |
| 15 | `rider_replica.lua` | `_isriding` | `player_classified` | `MountedActionFilter`, predicted mount speed |
| 16 | `sanity_replica.lua` | `_issane`, `_isinsanitymode` | `player_classified` | `SanityBadge`, lunacy post-process shaders |
| 17 | `sheltered_replica.lua` | `_issheltered` | None | Canopy shade interpolation (`OverrideShade`) |
| 18 | `stackable_replica.lua` | `_stacksize`, `_stacksizeupper` (12-bit), `_ignoremaxsize`, `_maxsize` | None | `ItemTile` stack count + `EntityScriptProxy` preview |
| 19 | `writeable_replica.lua` | None | `writeable_classified` | Auto-opens `WriteableWidget` on classified arrival |

## Agent Fast-Lookup Commands

Run from `dst-scripts/` to locate component attachments, replicas, saved fields, or action collectors:

```sh
# Find every prefab attaching a given component (e.g. "planarentity")
rg -n 'AddComponent\("planarentity"\)' scripts/prefabs

# Inspect all components implementing two-pass GUID restoration
rg -l 'function \w+:LoadPostPass' scripts/components

# Inspect client-visible action collectors for a component
rg -n '\bworkable\s*=\s*function' scripts/componentactions.lua
```

# Prefabs Module Map

`scripts/prefabs/` is the largest directory in the repository, holding **1,637 `.lua` files** (~472.6k lines) of
which **1,571** are listed in `PREFABFILES` (`scripts/prefablist.lua`) and **66** are shared factory/definition
modules (`player_common.lua`, `skilltree_*.lua`, `farm_plant_defs.lua`, `ruinsrespawner.lua`, etc.).

Across all 1,637 files, static registration calls account for:

- **2,526** direct `Prefab(name, fn, assets, deps)` calls (plus table-driven loop expansions such as 316 spiced
  dishes, 68 Crock Pot foods, 28 farm plant/seed pairs, 23 WX-78 circuits, walls, and turfs).
- **218** `MakePlacer(...)` placement ghost prefabs across 190 files (`scripts/prefabutil.lua`).
- **1,868** `CreatePrefabSkin(...)` cosmetic prefabs (`prefabskins.lua` / `skinprefabs.lua`).

```mermaid
flowchart LR
    Common["1. Common Pristine Phase\nCreateEntity() + C++ Add*()\nAnimState / Physics / Static Tags"]
    Pristine["2. Baseline Seal\ninst.entity:SetPristine()"]
    DoneClient["Return inst immediately\n(ReplicateEntity attaches replicas)"]
    Master["3. Authoritative Phase\nAddComponent(...) + SetStateGraph\nSetBrain + OnSave / OnLoad"]
    Common --> Pristine --> Split{"TheWorld.ismastersim?"}
    Split -->|false: Client| DoneClient
    Split -->|true: Master Sim| Master
```

## Complete Partition of All 1,637 Prefab Files

Every file in `scripts/prefabs/` maps to one of the 11 families below
(`185 + 72 + 98 + 110 + 183 + 139 + 165 + 112 + 82 + 247 + 244 = 1,637`).

| # | Prefab Family | Files | Direct `Prefab()` | `MakePlacer()` | `Skins` | Key Factories & Representative Modules |
| ---: | --- | ---: | ---: | ---: | ---: | --- |
| 1 | Survivors, Skill Trees, Pets & Classifieds | 185 | 233 | 26 | 0 | `player_common.lua` (`MakePlayerCharacter` x19), `player_common_extensions.lua`, `skilltree_defs.lua` + 17 `skilltree_*.lua`, `player_classified.lua`, `abigail.lua`, `wobysmall`/`wobybig`, `bernie_*`, `wx78_*`, `winona_*`, `pocketwatch*`, `slingshot*`, `battlesongs.lua`, `books.lua` |
| 2 | World, Shard, Network, Portals & Spawners | 72 | 105 | 1 | 0 | `world.lua`, `forest.lua`, `cave.lua`, `*_network.lua` (x6), `global.lua`, `hud.lua`, `multiplayer_portal.lua`, `migration_portal.lua`, `cave_entrance.lua`, `wormhole.lua`, `atrium_gate.lua`, `ruinsrespawner.lua` (`RuinsRespawner` x12), `pocketdimensioncontainers.lua` |
| 3 | Giants, Raid Bosses & Multi-Phase Arenas | 98 | 179 | 3 | 0 | `sharkboi_arena_shadow.lua`, `sharkboi_arena_shadow_data.lua`, `dragonfly.lua`, `bearger.lua`, `deerclops.lua`, `moose.lua`, `antlion.lua`, `beequeen.lua`, `toadstool.lua`, `stalker.lua` (3 forms), `klaus.lua`, `malbatross.lua`, `crabking*.lua`, `alterguardian_phase1..4*.lua`, `eyeofterror.lua`, `daywalker*.lua`, `sharkboi.lua`, `worm_boss*.lua`, `wagboss*.lua`, `charlie_npc`/`charlie_boss` |
| 4 | Land, Cave & Ocean Creatures, Herds & Dens | 110 | 174 | 3 | 0 | `clockwork_common.lua` (x5), `spider*.lua`, `hound*.lua`, `pigman.lua`, `bunnyman.lua`, `beefalo.lua`, `koalefant.lua`, `tallbird.lua`, `catcoon.lua`, `bat.lua`, `slurtle.lua`, `worm.lua`, `monkey.lua`, `tentacle*.lua`, `shadowcreature.lua`, `shark.lua`, `gnarwail.lua`, `squid.lua`, `critters.lua`, `chester.lua`, `hutch.lua` |
| 5 | Weapons, Armor, Clothing, Tools & Magic | 183 | 269 | 8 | 0 | `hats.lua`, `armor_*.lua`, `staff.lua`, `amulet.lua`, `hambat.lua`, `nightsword.lua`, `ruins_bat.lua`, `glasscutter.lua`, `whip.lua`, `boomerang.lua`, `blowdart.lua`, `axe`/`pickaxe`/`shovel`/`hammer`, `floatinglantern.lua`, `torch.lua`, `umbrella.lua`, `backpack.lua`, `krampus_sack.lua`, `bundle.lua` |
| 6 | Structures, Prototypers, Containers & Walls | 139 | 204 | 77 | 0 | `walls.lua` (`MakeWall`), `turfs.lua` (`MakeTurf`), `fence.lua`, `scienceprototyper.lua`, `magicprototyper.lua`, `altar_prototyper.lua`, `carpentry_station.lua`, `moon_altar.lua`, `cookpot.lua`, `icebox.lua`, `treasurechest.lua`, `meatrack*.lua`, `firepit.lua`, `firesuppressor.lua`, `tent.lua`, `wardrobe.lua`, `telebase.lua`, `townportal.lua` |
| 7 | Flora, Trees, Farm Crops, Resources & Food | 165 | 297 | 11 | 0 | `farm_plants.lua` (`MakeFarmPlant`), `farm_plant_defs.lua`, `weed_defs.lua`, `fertilizer_nutrient_defs.lua`, `ancienttree_defs.lua`, `evergreens.lua`, `deciduoustrees.lua`, `mushtree*.lua`, `moontree.lua`, `berrybush.lua`, `grass.lua`, `sapling.lua`, `rock*.lua`, `veggies.lua`, `meats.lua`, `preparedfoods.lua`, `spicedfoods.lua` |
| 8 | Boating, Seafaring, Ocean Fishing & Docks | 112 | 218 | 27 | 0 | `boat.lua` (6 hulls), `boat_bumpers.lua`, `boat_cannon.lua`, `boat_leak.lua`, `boat_magnet*.lua`, `boat_rotator.lua`, `mast.lua`, `oar.lua`, `anchor.lua`, `steeringwheel.lua`, `walkingplank.lua`, `winch.lua`, `oceanfishingrod.lua`, `oceanfish.lua`, `oceantree*.lua`, `waterplant*.lua`, `wave*.lua`, `dock_*.lua`, `powdermonkey.lua`, `hermitcrab.lua` |
| 9 | Lunar & Shadow Rifts, Thralls & Wagpunk | 82 | 140 | 6 | 0 | `rift_portal_defs.lua`, `lunarrift_portal.lua`, `shadowrift_portal.lua`, `lunarrift_crystals.lua`, `lunarthrall_plant*.lua`, `shadowthrall_*.lua`, `lunar_grazer.lua`, `fused_shadeling*.lua`, `gelblob*.lua`, `miasma_cloud_fx.lua`, `lunar_forge.lua`, `shadow_forge.lua`, `*lunarplant*`, `*voidcloth*`, `*dreadstone*`, `wagdrone_common.lua`, `wagpunk_*`, `itemmimic.lua` |
| 10 | Festivals, Events, Archives/Vault & Stage | 247 | 393 | 55 | 0 | `armor_wintersfeastbug.lua`, `singingshell_wintersfeastbug.lua`, `wintersfeast*.lua`, `winter_tree.lua`, `halloween*.lua`, `pumpkincarver.lua`, `carnivalgame_common.lua` (x8), `yot*` shrines & race kits, `charlie_stage*.lua`, `costume_*.lua`, `mask_*.lua`, `playbill*.lua`, `archive_*.lua`, `vault*.lua`, `atrium_markers.lua`, `balatro_*.lua`, `lavaarena_*.lua`, `quagmire_*.lua` |
| 11 | FX, Projectiles, Buffs, Skins & Shared Defs | 244 | 314 | 1 | 1,868 | `iceskater_fx.lua`, `lantern_dessert_fx.lua`, `nightsword_dessert_fx.lua`, `fx.lua` (instantiates 505 `scripts/fx.lua` entries), `skinprefabs.lua`, `torchfire_common.lua`, `lighterfire_common.lua`, `waxed_plant_common.lua`, `*_fx.lua`, `*_buff.lua`/`*_debuff.lua`, `hitsparks_fx.lua`, `damagenumber.lua`, reticule/warning prefabs |

## Complete Target-Scoped Classified Prefabs (All 15 `*_classified.lua` Files)

Every `*_classified` entity sets `persists = false`, adds tag `"CLASSIFIED"`, and calls
`inst.Network:SetClassifiedTarget(target)` so private netvars replicate **only** to the authorized player client
(`nil` broadcasts to all in-range clients; `self` suppresses replication).

| # | Prefab File | Attached Parent | `SetClassifiedTarget` Scope | Synced NetVars & Purpose |
| ---: | --- | --- | --- | --- |
| 1 | `player_classified.lua` | Player (`inst.player_classified`) | Owning player | ~110+ netvars: vitals, special meters, temp/moisture, storms/acid, builder recipes/buffers, combat cooldown, rider mount, SG `currentstate`, `locomotor` speeds. |
| 2 | `inventory_classified.lua` | Player (`replica.inventory.classified`) | Owning player (`self` when closed) | Active cursor item, `itemslots[1..MAX]`, `equipslots`, `heavylifting`, optimistic 2s UI slot previews, slot RPCs. |
| 3 | `container_classified.lua` | Container (`replica.container.classified`) | Opener (`nil` if `opencount > 1`; `inst` if `0`) | Pooled slot items, `infinitestacksize`, `readonlycontainer`, optimistic slot previews, container RPCs. |
| 4 | `container_closed_receiveitem_classified.lua` | Player / Container | Receiving player (0.2s lifetime) | 3-netvar pulse (`item`, `isstack`, `isclosed`) driving closed-container receive animations. |
| 5 | `inventoryitem_classified.lua` | Item (`replica.inventoryitem.classified`) | Holder/opener (`nil` if multi; `inst` on ground) | Dynamic `image`/`atlas`, `percentused`, `perish`, `recharge`, deploy spacing/mode, `attackrange`, `walkspeedmult`, item wetness/temp. |
| 6 | `constructionsite_classified.lua` | Construction site | Active `builder` player (`inst` idle) | `_slotcounts[1..4]` (`net_byte`) for active construction UI. |
| 7 | `writeable_classified.lua` | Sign / Writeable | Active `writer` player (`inst` idle) | 0 custom netvars -- replication arrival opens `WriteableWidget`; removal closes it. |
| 8 | `attunable_classified.lua` | Player | Attuned `player` | `source_guid` (`net_uint`) registering meat effigies/resurrection graves in client `attuner`. |
| 9 | `pet_hunger_classified.lua` | Pet -> Player (`pet_hunger_classified`) | Owning `player` | `currenthunger`, `maxhunger`, `flags`, `build` (re-parented to player to work beyond pet cull range). |
| 10 | `woby_commands_classified.lua` | Woby -> Walter | Owning Walter player | Woby ref, skill toggles (`sit`, `pickup`, `foraging`, `working`, `sprinting`, `shadowdash`), courier coordinates, `RPC.WobyCommand`. |
| 11 | `wx78_classified.lua` | WX-78 / Backup Body | Owning WX-78 player | Charge bars, `upgrademodulebars[bar][slot]`, shield values, active body/drone counts, HUD status flags. |
| 12 | `lucy_classified.lua` | Lucy the Axe | Possessing Woodie | Private `talker:Say` string IDs and audio played only to Woodie. |
| 13 | `shadow_battleaxe_classified.lua` | Shadow Maul | Equipped bearer | Private sentient weapon dialogue and audio played only to bearer. |
| 14 | `voidcloth_scythe_classified.lua` | Shadow Reaper | Equipped bearer | Private thrall-voiced dialogue and audio played only to bearer. |
| 15 | `wagpunkhat_classified.lua` | W.A.R.B.I.S. Hat | Equipped bearer | Private W.A.R.B.I.S. targeting voice/text lines played only to bearer. |

## Complete Global World & Shard Network Prefabs (All 6 `*_network.lua` Files)

All 6 network entities call `SetCanSleep(false)` and `persists = false` (persisted explicitly under
`save.world_network` and `save.shard_network` in `SaveGame`).

| # | Prefab File | Global Binding | Native Network Proxy | Attached Components |
| ---: | --- | --- | --- | --- |
| 1 | `world_network.lua` | `MakeWorldNetwork` factory | `AddShardClient()` + `AddNetwork()` | `shardstate`, `autosaver`, `clock`, `worldtemperature`, `seasons`, `worldreset`, `worldvoter` |
| 2 | `forest_network.lua` | `TheWorld.net` (Surface) | `MakeWorldNetwork` | Base + `weather`, `moonstorms`, `sharkboimanagerhelper`, `wagpunk_floor_helper`, `lunarhailbirdsoundmanager` |
| 3 | `cave_network.lua` | `TheWorld.net` (Caves) | `MakeWorldNetwork` | Base + `caveweather`, `quaker`, `nightmareclock`, `fumarolelocaltemperature` (+ cave temp locus) |
| 4 | `lavaarena_network.lua` | `TheWorld.net` (The Forge) | `AddNetwork()` | `autosaver`, `worldcharacterselectlobby`, `lavaarenaeventstate`, `lavaarenamusic` |
| 5 | `quagmire_network.lua` | `TheWorld.net` (The Gorge) | `AddNetwork()` | `autosaver`, `quagmire_music`, `quagmire_recipebook`, `quagmire_recipeprices`, `quagmire_hangriness`, `worldcharacterselectlobby` |
| 6 | `shard_network.lua` | `TheWorld.shard` (Server-only) | `AddShardNetwork()` | `shard_clock`, `shard_seasons`, `shard_sinkholes`, `shard_players`, `shard_worldreset`, `shard_worldvoter`, `shard_autosaver`, `shard_daywalkerspawner`, `shard_mermkingwatcher`, `shard_wagbossinfo`, `shard_charlieinfo` |

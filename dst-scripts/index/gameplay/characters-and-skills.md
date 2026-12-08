# Survivors, `MakePlayerCharacter`, and Skill Trees

Every playable character prefab (`scripts/prefabs/wilson.lua`, `wendy.lua`, `wx78.lua`, ...) delegates construction
to **`MakePlayerCharacter`** (`scripts/prefabs/player_common.lua` + `player_common_extensions.lua`). Unlike world
props, player entities set `inst.persists = false` and serialize independently via `TheNet:SerializeUserSession`.

## Three-Phase `MakePlayerCharacter` Assembly

```mermaid
flowchart LR
    P1["1. Common Pristine (Server + Clients)\nC++ Proxies + '_' Tags + Client Cmps\ncommon_postinit -> SetPristine()"]
    Split{"ismastersim?"}
    P1 --> Split
    Split -->|No: Client| Own{"OnSetOwner:\ninst == ThePlayer?"}
    LocalC["Attach actionpicker, controller, voter\n+ predicted locomotor/SG + PlayerHud"]
    Own -->|Yes| LocalC
    P2["2. Classified Child Spawn\nSpawn player_classified (+ wx78_classified)\nSetClassifiedTarget(inst) on setowner"]
    Split -->|Yes: Master Sim| P2
    P3["3. Authoritative Server Phase\nAddComponent (combat, planar, vitals...)\nBind SGwilson -> master_postinit"]
    P2 --> P3
```

## Complete 19-Survivor Comparison Matrix (`DST_CHARACTERLIST`)

Baseline constants (`scripts/tuning.lua`): `WILSON_HEALTH = 150`, `WILSON_HUNGER = 150`, `WILSON_SANITY = 200`,
`WILSON_DAMAGE = 34`, `calories_per_day = 75`.

| Survivor | HP / Hunger / Sanity | Skill Tree | Unique Components, Multipliers & Core Mechanics |
| --- | :---: | :---: | --- |
| `wilson` | 150 / 150 / 200 | Live | `beard` (insulation + skill food slot), alchemy transmutations, torch toss reticule. |
| `willow` | 150 / 150 / 120 | Live | `fire_damage_scale = 0`, `fuelmaster`, `bernieowner` (`bernie_big` taunt), `willow_ember` pyrokinetics (`controlled_burn` halts fire spread). |
| `wolfgang` | 200 / 200 / 200 | Live | `mightiness` (`0..100` via `dumbbelllifter`/`mighty_gym`: `0.75x` / `1.0x` / `2.0x` physical damage), `coach`, `expertsailor`, `1.1..2.0x` dark/monster sanity drain. |
| `wendy` | 150 / 150 / 200 | Live | `0.75x` physical `damagemultiplier`, `ghostlybond` (`abigail` 150/300/600 HP + 15/25/40 AoE; Vex gives `1.1x` global + `1.4x` Wendy physical **and** planar mult), `elixirbrewer`. |
| `wx78` | 100 / 100 / 100 | Live | `upgrademoduleowner` (6 bars, **23 ALPHA/BETA/GAMMA circuits** unlocked across **42** `wx78_scanner_item` scans in `wx78_moduledefs.lua`), eats gears, ignores spoilage, wetness drains charge/shield, `wx78_shield`, drones & `wx78_backupbody`. |
| `wickerbottom` | 125 / 150 / 250 | Stub | `reader` + `bookbuilder` (`books.lua`), `science_bonus = 1`, `insomniac` (cannot sleep), harsher stale/spoiled food penalties. |
| `woodie` | 150 / 150 / 200 | Live | Sentient `lucy` (`lucy_classified`), `wereness` + `wereeater` (Beaver `worker` / Moose `tackler` / Goose water-sprint), walking stick & treeguard idols. |
| `wes` | 75 / 75 / 75 | None | `balloonomancer`, `0.75x` damage & work efficiency, negative insulation, higher hound/lightning target weight. |
| `waxwell` | 75 / 150 / 200 | Stub | `magician` (shadow pocket container), `reader` (`waxwelljournal` at `2.5x` book sanity cost; summons `shadowworker`/`protector`/`striker`/`dancer` via `maxsanity` penalty), high dapperness. |
| `wathgrithr` | 200 / 120 / 120 | Live | Meat-only diet, `1.25x` physical damage, `25%` innate `health.absorb`, `battleborn` life/sanity leech, `singinginspiration` (up to 3 `battlesongs`), shield parry & charged spear. |
| `webber` | 175 / 175 / 100 | Stub | `monster` + `spiderwhisperer` (befriends/upgrades dens, `switcherdoodles`), `strongstomach` (no monster meat penalty), silk `beard`. |
| `winona` | 150 / 150 / 200 | Live | `handyperson` (`fastbuilder` + `hungrybuilder`), blocks 1 Charlie darkness hit (`grue`), `roseinspectableuser` / `inspectaclesparticipant`, catapults/spotlights/batteries/telepads, `charlie_vinesave` death-save. |
| `warly` | 150 / 250 / 200 | Stub | `masterchef`, `1.2x` hunger burn, eats **only Crock Pot dishes**, `foodmemory` (2-day repeat decay `0.9 -> 0.8 -> 0.65 -> 0.5 -> 0.3x`), portable cookpot/blender/spicer. |
| `wortox` | 200 / 175 / 150 | Live | `monster`, `souleater` (`0.5x` normal food; eats `wortox_soul`, overloads >20 without `wortox_souljar`), Soul Hop (`blink`), Naughty/Nice skill inclination. |
| `wormwood` | 150 / 150 / 200 | Live | `plantkin` (`0x` HP from food; healed via `fertilizable`), `1.25x` fire damage, 3-stage `bloomness` (up to `1.2x` speed & auto-tending crops), plant-linked sanity. |
| `wurt` | 150 / 200 / 150 *(250/250/200 w/ King)* | Live | `playermerm`, strict vegetarian (`1.33x` veggie calories), `stronggrip` (no wet slip), zero moisture sanity loss, `reader`, Merm King royal buffs & swamp marsh speed. |
| `walter` | 130 / 110 / 200 | Live | Zero aura/darkness/ghost sanity drain; **loses sanity strictly from HP damage & missing HP**, bee allergy, `storyteller`, `wobysmall` <-> ridable/courier `wobybig`, modular `slingshot`. |
| `wanda` | 60 "yrs" *(Age 20..80)* | Stub | `health.redirect` -> `oldager` (`0.4x` incoming damage queued into smooth aging DoT + `1 yr / 40s` natural tick; healed only by `pocketwatch_heal`). Old age gives `1.75x` `shadow_item` damage. |
| `wonkey` | 125 / 175 / 100 | None | Seamless curse swap (`seamlessplayerswapper`) at 10 `cursed_monkey_token`s; fast quadruped momentum sprint; aggroed by pigs, ignored by pirates. |

## Skill Tree Architecture (`skilltree_defs.lua`, `skilltreedata.lua`, `skilltreeupdater.lua`)

- **12 Active Trees + 32-Bit Wire Limit**: 12 survivors expose live skill trees (5 have stub files commented out in
  `SKILLTREE_METAINFO`; `wes` and `wonkey` have none). `CreateSkillTreeFor` assigns selectable nodes `rpc_id`
  `0..31`, packed into a single 32-bit integer bitmask (`skillselection[1]`).
- **DAG Gate Compilation**: `connects` edges compile into **OR-gates** (`must_have_one_of`); `locks` predicates
  compile into **AND-gates** (`must_have_all_of`). Affinity boss locks (`MakeFuelWeaverLock`,
  `MakeCelestialChampionLock`) verify account-wide `TheGenericKV` boss kill flags and enforce mutual exclusion
  between `lunar_favor` and `shadow_favor` tags.
- **Insight XP & Spawn Handshake**: `SKILL_THRESHOLDS` grants up to **15 skill points over 68 cumulative survival
  days**, persisted locally and in `TheInventory`, then re-validated on server join via `SendFromSkillTreeBlob` ->
  `RPC.AddSkillXP` / `RPC.SetSkillActivatedState` -> `POSTACTIVATEHANDSHAKE.READY`.

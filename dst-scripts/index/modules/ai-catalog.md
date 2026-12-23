# AI and StateGraph Module Map

This catalog classifies all **265 files** in `scripts/stategraphs/` (~181.8k lines) and all **200 files** in
`scripts/brains/` (~30k lines). (The **29** reusable Behaviour Tree leaf/decorator nodes in `scripts/behaviours/`
are cataloged 1-by-1 in [Support Packages](support-packages.md#ai-behaviour-nodes); runtime execution lives in
[AI and Animation](../ai/README.md).)

```mermaid
flowchart LR
    subgraph Decision["Decision Layer (200 files)"]
        BCommon["4 Shared Subtree Helpers\nbraincommon / beecommon\nwobycommon / wx78_shadowdrone"]
        Brains["196 Brain Classes\nPriorityNode + 29 Behaviours"]
    end
    subgraph Presentation["Presentation & Action Layer (265 files)"]
        SGCommon["6 Shared State Helpers\ncommonstates + 5 SG*_common"]
        SGs["259 StateGraph Definitions\nStates / Timelines / ActionHandlers"]
    end

    BCommon --> Brains
    SGCommon --> SGs
    Brains -->|"1:1 (standard mobs)\nN:1 (pig/merm/bunny variants)\n1:N (10 critters -> crittersbrain)"| SGs
```

## Structural Cardinality Patterns (`StateGraph` Vs `Brain`)

Why does DST have **265** StateGraph files vs **200** Brain files? Four structural patterns explain the difference:

| Pattern | Cardinality | Examples |
| --- | --- | --- |
| **SG-Only Interactive Props & Structures** | `1 SG : 0 Brains` | **65+ SGs**: `SGboat`, `SGanchor`, `SGboatcannon`, `SGfiresuppressor`, `SGmighty_gym`, `SGmultiplayerportal`, `SGwormhole`, `SGpigking`, `SGmermking`, `SGtentacle`, `SGeyeplant`, `SGcarnivalgame_*`. Driven purely by components/events. |
| **Player Input / Predicted StateGraphs** | `4 SGs : 0 Active Brains` | `SGwilson` + `SGwilson_client`, `SGwilsonghost` + `SGwilsonghost_client` (driven by `PlayerController`; `wilsonbrain.lua` is an unused 22-line legacy stub). |
| **Shared Creature StateGraph (`1 SG : N Brains`)** | `1 SG : 2..4 Brains` | `SGpig` -> `pigbrain`, `pigguardbrain`, `moonbeastbrain`, `frankenpigbrain`; `SGmerm` -> `mermbrain`, `mermguardbrain`, `mummymermbrain`; `SGbunnyman` -> `bunnymanbrain`, `beardbunnymanbrain`, `vampirebunnybrain`. |
| **Shared Critter Brain (`N SGs : 1 Brain`)** | `10 SGs : 1 Brain` | `SGcritter_bulbin`, `dragonling`, `eets`, `eyeofterror`, `glomling`, `kitten`, `lamb`, `lunarmothling`, `perdling`, `puppy` all run `crittersbrain.lua`. |
| **Headless Coordinator Brains (`0 SGs : 1 Brain`)** | `0 SGs : 2 Brains` | `archive_securitypulsebrain.lua` (drives `locomotor` directly without an SG) and `shadowthrall_centipede_controller_brain.lua` (arbitrates between two `shadowthrall_centipede_head` entities). |

## Complete 7-Family Partition (265 StateGraphs & 200 Brains)

Every file in `scripts/stategraphs/` (`6 + 5 + 37 + 40 + 29 + 53 + 95 = 265`) and `scripts/brains/`
(`4 + 4 + 27 + 37 + 14 + 9 + 105 = 200`) belongs to one of the 7 families below.

| # | Family | `stategraphs/` | `brains/` | Representative Modules & Architectural Notes |
| ---: | --- | ---: | ---: | --- |
| 1 | Shared Helper & Subtree Modules | 6 | 4 | **SGs**: `commonstates.lua` (26 `CommonStates.Add*` + `CommonHandlers`), `SGcritter_common.lua`, `SGdaywalker_common.lua`, `SGshadow_chesspieces.lua`, `SGwilson_gymstates.lua`, `SGwx78_common.lua`. **Brains**: `braincommon.lua` (panic triggers, leader work/pickup assist, saltlick anchor, chassis possess), `beecommon.lua`, `wobycommon.lua`, `wx78_shadowdrone_braincommon.lua`. |
| 2 | Players, Client Prediction & Headless | 5 | 4 | **Player/Ghost**: `SGwilson`, `SGwilson_client`, `SGwilsonghost`, `SGwilsonghost_client` (+ unused `wilsonbrain`). **Parasite-Hosted Player**: `SGplayer_hosted` + `hostedbrain`. **Headless Brains**: `archive_securitypulsebrain`, `shadowthrall_centipede_controller_brain`. |
| 3 | Followers, Critters, Pets & Drones | 37 | 27 | **10 Critter SGs** -> `crittersbrain`. **1:1 Companions**: `abigail`, `bernie`/`berniebig`, `chester`, `glommer`, `kitcoon`, `ticoon`, `polly_rogers`, `shadowwaxwell`, `smallbird`, `smallghost` (+ `graveguard_ghostbrain`), `wobysmall`/`wobybig`, `wormwood_*`, `wx78_possessedbody*`, `wx78_scanner`, `wx78_shadowdrone_*`, `lavaepetbrain`, `friendlyfruitflybrain`. **SG-only props**: `SGwx78_drone_scout`/`_zap`, `SGwinona_storage_robot`, `SGwortox_decoy`, `SGballoonheld`. |
| 4 | Multi-Phase Raid Bosses & Giants | 40 | 37 | **Per-Phase Prefab/SG/Brain**: `alterguardian_phase1..4_lunarrift` (4 SGs, 4 Brains). **Live `SetStateGraph` + `SetBrain` Swaps**: `SGantlion` (docile, `brain=nil`) <-> `SGantlion_angry` + `antlionbrain`; `SGdaywalker_imprisoned` -> `SGdaywalker`; `SGdaywalker2_buried` -> `SGdaywalker2`; `SGsharkboi` <-> `SGsharkboi_water`. **Composite Multi-Entity**: `SGworm_boss_head` + `_tail` (0 Brains); `crabking` + `crabkingclaw` + `SGcrabking_cannontower`; `wagboss_robot` + `wagdrone_*`. **1:1 Bosses**: `bearger`, `deerclops`, `dragonfly`, `moose`, `beequeen`, `toadstool`, `klaus`, `minotaur`, `malbatross`, `stalker*`, `eyeofterror`, `charlie_boss*`, `shadow_bishop`/`knight`/`rook`, `Leif`, `warg`. |
| 5 | NPCs, Stageplay, Carnival & Minigames | 29 | 14 | **Mobile (SG + Brain)**: `hermitcrab`, `wanderingtrader`, `wagstaff_npc`, `carnival_host`, `carnival_crowkid`, `carnivalgame_herding_chick`, `stagehand`, `stageusher`, `pigelite*`, `rabbitking*`, `boatrace_*`. **Stationary (16 SG-only)**: `SGpigking`, `SGmermking`, `SGmonkeyqueen`, `SGcharlie_npc`, `SGcharlie_heckler`, `SGcharlie_stage_post`, `SGyotb_stage`, `SGbalatro_machine`, `SGhermitcrab_teashop`, `SGboatrace_start`, `SGcarnivalgame_*` (5 arcade machines). |
| 6 | Boats, Structures, Plants & Hazards | 53 | 9 | **44 SG-only Structures/Props**: Naval (`SGboat`, `SGboat_ice`, `SGanchor`, `SGboatbumper`, `SGboatcannon`, `SGboatmagnet*`, `SGboatrotator`, `SGwalkingplank`, `SGwinch`, `SGoceantrawler`, `SGwave*`); Structures (`SGfiresuppressor`, `SGmighty_gym`, `SGrat_gym`, `SGmoondial`, `SGmultiplayerportal`, `SGwormhole*`, `SGfarmplow`, `SGfence_electric`, `SGtrap`, `SGshadow_trap`); Plants/Hazards (`SGdeciduoustree`, `SGeyeplant`, `SGlunarthrall_plant`, `SGtentacle*`, `SGshadowtentacle*`, `SGgelblob`, `SGfused_shadeling_bomb`). **9 Stationary SG+Brain Pairs**: `eyeturret`, `winona_catapult`, `lureplant` (`ControlMinions`), `waterplant`, `lunarthrall_plant_vine`, `waveyjoneshand`, `tornado`, `spore`, `moonstormstatic`. |
| 7 | Standard Creatures & Lunar/Shadow Mobs | 95 | 105 | `SGwintersfeastbug` and `wintersfeastbugbrain` handle the seasonal beetle. Fauna, cave monsters, ocean wildlife, and rift thralls. Brains exceed SGs (`105` vs `95`) due to **1:N shared SGs**: `SGpig` (x4 brains), `SGmerm` (x3), `SGbunnyman` (x3), `SGBeefalo` (x2), `SGbee` (x2), `SGbutterfly` (x2), `SGbird_mutant` (x2), `SGbrightmare_gestalt` (x2), `SGlunarthrall_plant_gestalt` (x2), `SGslurtle` (x2), `SGmonkey` (x2). SG-only wildlife: `SGantchovies`, `SGabysspillar_minion`, `SGgingerdeadpig`, `SGsalty_dog`. |

## Agent Fast-Lookup Commands

```sh
# Find which prefabs bind a specific StateGraph or Brain
rg -n 'SetStateGraph\("SGpig"\)|require\("brains/.*pig.*"\)' scripts/prefabs

# Inspect all ActionHandlers registered across creature StateGraphs
rg -n 'ActionHandler\(ACTIONS\.' scripts/stategraphs
```

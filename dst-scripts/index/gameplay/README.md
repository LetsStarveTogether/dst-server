# Gameplay Systems

This directory documents **Layer 1E** of the DST Lua architecture: how player characters, skill trees,
physical/planar combat math, vitals, cooking, cyclic soil-nutrient farming, 958-recipe crafting, boat physics, and
Lunar/Shadow rift ecosystems compose `Prefab` s, `Component` s, `Action` s, `StateGraph` s, and `Replica` s.

*(For file-level prefab and component inventories, see [Prefabs Module Map](../modules/prefabs.md) and
[Components Module Map](../modules/components.md).)*

## Subsystem Pages

| Guide | Core Questions Answered | Primary Source Files |
| --- | --- | --- |
| [Survivors, `MakePlayerCharacter`, and Skill Trees](characters-and-skills.md) | How does `MakePlayerCharacter` split common, `player_classified`, and master-only assembly? How do all 19 survivors differ in stats and perks? How do the 32-bit skilltree RPC bitmask and boss affinity locks work? | `prefabs/player_common.lua`, `prefabs/skilltree_defs.lua`, `skilltreedata.lua`, `wx78_moduledefs.lua` |
| [Combat, Planar Damage, and Armor Mitigation Pipeline](combat-and-damage.md) | Why don't character damage multipliers scale planar damage? What is the exact 13-step `Combat:GetAttacked_Internal` order (max-absorption armor rule, equal-split `planardefense`, `PlanarEntity` square-root curve, `Health:DoDelta`)? | `components/combat.lua`, `components/inventory.lua`, `components/planarentity.lua`, `components/spdamageutil.lua`, `components/health.lua` |
| [Survival Vitals, Cooking, Perishables, and Cyclic Farming](survival-food-farming.md) | How do Insanity vs Lunacy, hyperbolic insulation caps, wetness drying, Crock Pot max-priority selection, spoilage halving, and zero-sum 3-channel nutrient rotation -> Giant Crops work? | `components/sanity.lua`, `components/temperature.lua`, `components/moisture.lua`, `cooking.lua`, `components/farming_manager.lua`, `components/farmplantstress.lua` |
| [Inventory, Crafting, Boating, Factions, and Events](crafting-boating-factions.md) | How do specialized pocket containers, `Recipe2` sub-ingredient auto-crafting, $0.7^n$ multi-mast boat thrust, 6-sector hull leaks, Lunar vs Shadow alignments, and Stageplay choreography work? | `components/inventory.lua`, `containers.lua`, `recipes.lua`, `components/builder.lua`, `components/boatphysics.lua`, `components/hullhealth.lua`, `components/stageactingprop.lua` |

## Cross-Layer Gameplay Feature Trace

```mermaid
flowchart LR
    Player["MakePlayerCharacter\n(19 Survivors + SkillTree)"] --> Action["ACTIONS (308)\n+ BufferedAction"]
    Action --> SG["SGwilson / Creature SG\nTimeline PerformBufferedAction"]
    SG --> Auth["Authoritative Components\ncombat / health / sanity / stewer\nfarming_manager / builder / boatphysics"]
    Auth --> World["TheWorld Directors\nriftspawner / weather / hounded\nwalkableplatformmanager"]
    Auth & World --> Sync["Replica + player_classified\n-> HUD Badges / CraftingMenu"]
```

## Quick Verification Commands (`dst-scripts/`)

```sh
# Trace MakePlayerCharacter assembly and incoming 13-step combat damage resolution
rg -n "local function MakePlayerCharacter|SetClassifiedTarget" scripts/prefabs/player_common.lua
rg -n "function Combat:(CalcDamage|GetAttacked_Internal)|function PlanarEntity:AbsorbDamage" \
  scripts/components/combat.lua scripts/components/planarentity.lua

# Trace Crock Pot priority resolution, cyclic farm nutrients, and boat mast decay
rg -n "function CalculateRecipe" scripts/cooking.lua
rg -n "function Farming_Manager:CycleNutrientsAtPoint" scripts/components/farming_manager.lua
rg -n "0\.7" scripts/components/boatphysics.lua
```

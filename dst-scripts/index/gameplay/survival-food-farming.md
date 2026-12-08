# Survival Vitals, Cooking, Perishables, and Cyclic Farming

This guide summarizes DST's authoritative survival state machines (`hunger`, `sanity`, `temperature`, `moisture`,
`burnable`, ghost revival), Crock Pot priority resolution (`cooking.lua`), and zero-sum 3-nutrient crop rotation
(`farming_manager.lua`).

## Survival Vitals and Afflictions

| Component | Thresholds & Core Formula | Key Edge Cases |
| --- | --- | --- |
| **`hunger.lua`** | 1s tick: `dH = -hungerrate * dt * burnrate * burnratemodifiers:Get()`. At `0`, deals `-hurtrate * dt` (`cause = "hunger"`). | `nonlethal_hunger` world setting clamps starvation damage at `1 HP`. |
| **`sanity.lua`** *(Insanity vs Lunacy)* | **Insanity mode** (default): insane `<= 30%`, sane `>= 35%` (darkness drains; spawns `crawlinghorror`/`terrorbeak`).; **Lunacy mode** (`EnableLunacy` on Lunar Island, Archives, Moonstorms, Celestial Orb nights, `RIFT_MOON` turf, post-rift full moons): enlightened `>= 85%`, normal `<= 80%` (**inverts light**: bright light raises lunacy; darkness has 0 drain; spawns `gestalt`s). | Multiplayer ghost drain scales with group resistance: `min(N_ghost, MAX) * (1 - max(0, 1 - N_ghost / N_alive)^2)`. Max penalty never drops `maxsanity` below `5`. |
| **`temperature.lua`** | Freezing `< 0`, Overheating `> 70`. Sums world temp, shade, wetness chill (`-Lerp(0, maxpenalty, moisture%)`), carried/world `heater`s (`1 - d^2/100`), and hot/cold food belly delta. Insulation (`I`, `SEG_TIME = 30`) hyperbolically caps adverse drift: cooling `>= -30 / (30 + I_winter)`, heating `<= 30 / (30 + I_summer)`. | Caves dampen world temperature around `CAVES_TEMP_LOCUS`; cave fumaroles blend local heat via `fumarolelocaltemperature`. |
| **`moisture.lua`** | `0..100` (`wet` tag `>= 20`; tool-slip roll `>= 80`). Wetting: `inSine(precip, 0, 0.75, 1) * (1 - clamp(shelter + equip_wp + inherent_wp, 0, 1))`. Drying runs **only when `moisturerate == 0`** (heater + ambient + `inExpo` self-moisture + desiccants). | WX-78 loses charge/shield above minimum moisture; Wurt (`stronggrip`) never slips wet tools. |
| **`freezable.lua` & `grogginess.lua`** | `grogginess` slows movement and knocks out at `>= GetResistance()` (fire cancels). `freezable` raid bosses with `diminishingreturns` gain `+0.25 * resist` per freeze (up to `+2.5x`, decaying `-0.1 / 30s`, shrinking freeze duration down to `0.1x`). | Dealing `>= damagetobreak` shatters `FROZEN` state immediately. |
| **`burnable.lua` & `propagator.lua`** | Wildfires start `smoldering` (`2s` ticks, quenched by rain) -> `Ignite()` -> `propagator` (`0.5s` ticks, range `* 0.67` in Spring) radiates heat until neighbor `currentheat > flashpoint`. | Willow's `controlled_burn` suppresses flashpoint spread to neighboring props. |
| **Ghost & Revival** (`hauntable.lua`) | Death enters `SGwilsonghost` (`USERFLAGS.IS_GHOST`), freezes vitals at `2/3` hunger & `1/2` sanity. | Revival paths: `HAUNT_INSTANT_REZ` (Touch Stone, Life Giving Amulet, Meat Effigy, Second Chance Watch), `reviver` Heart (`+25%` max HP penalty), Endless Portal, Wendy Grave, WX Backup Body, Winona Charlie Rose. |

## Crock Pot Solver and Perishable Decay (`cooking.lua`, `stewer.lua`, `perishable.lua`)

```mermaid
flowchart LR
    Slots["4 Cooker Slots\nAggregate 16 tags:\nmeat, veggie, fruit, fish, egg,\nsweetener, monster, inedible..."]
    Filter["Evaluate all recipes:\ntest(cooker, names, tags) == true"]
    Slots --> Filter
    Filter --> MaxP["Keep ONLY candidates tied\nfor MAXIMUM recipe.priority"]
    MaxP --> Pick["Weighted random choice\nby recipe.weight"]
    Pick --> Fresh["Halve accumulated spoilage:\nout_fresh = 1 - 0.5 * (1 - avg_in_fresh)"]
```

- **Recipe Counts**: **68** universal dishes (`preparedfoods.lua`) + **11** Warly-only dishes
  (`preparedfoods_warly.lua`) + **2** non-foods (`preparednonfoods.lua`: `batnosehat`, `dustmeringue`) + **316**
  Warly spiced variants (`spicedfoods.lua`: `4 x 79` across Garlic defense, Sugar work-speed, Chili attack+warmth,
  Salt `+25%` base heal).
- **Freshness Bands & `Perishable` Multipliers**:
  - **Fresh (`>= 50%`)**: `100%` stats | **Stale (`20%..50%`)**: `1/3` HP, `2/3` hunger, `0` positive sanity |
    **Spoiled (`<= 20%`)**: `0` HP, `1/2` hunger, `-SANITY_SMALL`.
  - Decay rate multiplies container preserver (`icebox` `0.5x`, `saltbox` `0.25x`, frozen in fridge `0x`), ground
    (`1.5x` + acid rain bonus rot), wet (`1.3x`), season (`0.75x` winter / `1.25x` summer), and
    `PERISH_GLOBAL_MULT`. Stack merges average freshness by stack count.

## Zero-Sum Cyclic Nutrients and Giant Crops (`farming_manager.lua`, `farmplantstress.lua`)

`farming_manager` packs three nutrient channels (`n1` Growth Formula, `n2` Compost, `n3` Manure, each `0..100`) into
24-bit per-tile data across **14 crop species** (`farm_plant_defs.lua`) and **4 weeds** (`weed_defs.lua`):

- **Zero-Sum Nutrient Conservation (`CycleNutrientsAtPoint`)**: At each of the 4 growth transitions
  (`seed -> sprout -> small -> med -> full`), whatever total nutrient sum a crop consumes from its input channel(s)
  (`S=8 / M=16 / L=24` or `12/24/48`) is **deposited 1:1 back into its unconsumed channel(s)**. Complementary crop
  pairs/trios (e.g., **Tomato + Potato** `1:1`, or **Carrot + Corn + Potato** `1:1:1`) sustain 100% fertility
  indefinitely without external fertilizer!
- **7-Stressor Checkpoints -> Harvest Tier (`0..28` Cumulative Stress Points)**: Each transition tests 7 binary
  stressors (`nutrients`, `moisture >= 10% uptime`, `killjoys` weeds/rot, `family >= 4 kin`,
  `overcrowding > 10/tile`, `season`, `happiness` tending):

| Final Stress Points | Stress Tier | Harvest Yield |
| :---: | --- | --- |
| **`0 - 1`** | `NONE` | **Oversized Giant Crop** (hammer for `2-3` crops + `2-3` seeds; blocked on `randomseed`) |
| **`2 - 6`** | `LOW` | `1` crop + `2` seeds |
| **`7 - 11`** | `MODERATE` | `1` crop + `1` seed |
| **`12 - 28`** | `HIGH` | `1` crop + `0` seeds |

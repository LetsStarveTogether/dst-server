# Inventory, Crafting, Boating, Factions, and Events

This guide connects DST's item/container storage, the `Builder` component, Newtonian boat & hull-leak physics,
Lunar/Shadow rift alignments, 14 special events, and multi-actor stageplays.

## Inventory, Specialized Pockets, Containers, and Durability

- **Slot & Specialized Pocket Routing (`components/inventory.lua`, `containers.lua`)**: Players hold 15 `itemslots`,
  4 `equipslots` (`HANDS`, `HEAD`, `BODY`, `BEARD`), a cursor `activeitem`, and an optional `BODY` overflow backpack
  (`103` container layouts in `scripts/containers.lua`). Closed **specialized pocket containers**
  (`container.priorityfn`: `slingshotammo_container`, `battlesong_container`, `wendy_elixir_container`)
  automatically intercept matching pickups before general inventory slots!
- **Infinite Stacks & Pocket Dimensions**: Applying `chestupgrade_stacksize` (Elastispacer) calls
  `container:EnableInfiniteStackSize(true)` (`stackable:SetIgnoreMaxSize(true)`). Shared shadow/magician storages
  (`shadow_container`, `rabbitkinghorn_container`) delegate via `container_proxy` to hidden singleton entities
  injected at `(0, 0)` by `worldentities.lua`.
- **The Durability Triad**:
  1. `finiteuses`: Discrete per-action wear scaled by `efficientuser`.
  2. `fueled`: Continuous/segmented drain (`BURNABLE`, `USAGE`, `MAGIC`, `NIGHTMARE`, `CHEMICAL`, `CAVE`,
     `SPIDER`), penalized by fuel wetness and boosted by Willow's `fuelmaster`.
  3. `rechargeable`: Cooldown timer (`chargetime * (1 + mod)`), locally ticked in `inventoryitem_classified` for
     smooth HUD sweeps.

## Crafting and Prototyping (`recipe.lua`, `recipes.lua`, `techtree.lua`, `builder.lua`)

- `recipes.lua` contains 968 `Recipe2`, 191 `DeconstructRecipe` and 5 legacy `Recipe` call sites outside line comments.
  `recipes_filter.lua` groups the menu into 26 filters, including `SPECIAL_EVENT` for Winter's Feast items.
  Of the 41 tech axes, `SCIENCE`, `MAGIC`, `SEAFARING`, `ANCIENT` and `MASHTURFCRAFTING` accept `*_bonus` offsets.
- **`Builder` Authoritative Rules**:
  - Activates nearest `prototyper` within `RESEARCH_MACHINE_DIST`, checks `builder_tag` / `builder_skill` /
    `limitedamount` / `TheInventory` skin ownership.
  - Discounts standard ingredients via `RoundBiasedUp(amt * ingredientmod)` (min `1`; **rejects `itemmimic` items**
    and auto-crafts missing sub-ingredients when invoked via `MakeRecipeFromMenu`!).
  - Deducts `character_ingredients` (`HEALTH` scaled `0.4x` for Wanda and non-lethal `current > cost`, `SANITY`,
    `MAX_HEALTH`, `MAX_SANITY`) and transfers weighted ingredient wetness onto the crafted product.

## Boating, Multi-Mast Physics, and 6-Sector Hull Leaks

```mermaid
flowchart LR
    Forces["Propulsion & Drag\nMasts (0.7^n decay) + Oars + Cannon (-1)\nCubic water drag + outExpo Anchor"]
    Phys["boatphysics.lua\nVelocity & Rudder Heading\n(angular turn speed drops at high V)"]
    Forces --> Phys
    Phys --> Plat["walkableplatform.lua\nSyncs passenger entities in radius\nPlayer & item ring colliders"]
    Hit["boatring Bumpers -> hullhealth.lua\n6 radial sectors + Cookie Cutter points\nsmall_leak (-0.5/s) | med_leak (-1.0/s)"]
    Phys -->|"Collision |n . v| > cos(75 deg)\n& speed > 2"| Hit
    Hit -->|"HP <= 0"| Sink["Abandon ship -> SinkEntity\nDrowns/washes passengers ashore"]
```

- **6 Hull Archetypes (`prefabs/boat.lua`)**: Standard `boat` (200 HP), `boat_ancient`, `boat_pirate`,
  `boat_otterden`, `boat_grass` (continuous decay; collisions deal direct HP instead of leaks), and `boat_ice`
  (melts). Leaks are permanently sealed with `boatpatch` / `treegrowthsolution` / `sewing_tape` or temporarily
  plugged by standing on them / `boatpatch_kelp`.

## Lunar Vs Shadow Factions, Festivals, and Stageplays

| System | Anchors | Core Mechanics |
| --- | --- | --- |
| **Lunar vs Shadow Alignment** | `riftspawner.lua`, `damagetypebonus.lua`, `damagetyperesist.lua`, `acidinfusible.lua` | Mobs carry `lunar_aligned` (183 refs) or `shadow_aligned` (164 refs); survivor skills & endgame gear grant `player_lunar_aligned` / `player_shadow_aligned` (scaling **both** physical and planar outgoing damage and multiplicative incoming resistance). **Lunar Rifts** (post-Celestial Champion) terraform `RIFT_MOON`, spawn crystals/grazers/Deadly Brightshades, and unlock `wagpunk_manager` + global full-moon Lunacy. **Shadow Rifts** (post-Fuelweaver) carve miasma pits, spawn `fused_shadeling`/`gelblob`/`shadowthrall_*`, and trigger Cave Acid Rain (`acidinfusible` buffs cave mobs). |
| **Followers & Herds** | `leader.lua`, `follower.lua`, `herd.lua` | `Leader` tracks direct `followers` + item-bound `itemfollowers` (Eye Bone, Star-Sky, Woby, Polly), broadcasting combat aggro; `Follower` leashes off-screen (`distsq > 1600`) and caches `userid` across reconnects. `Herd` (`maxsize = 12`) merges depleted herds (`< 4`) and recenters home to member centroid. |
| **14 Special Events** | `constants.lua` (`SPECIAL_EVENTS`) | `HALLOWED_NIGHTS`, `WINTERS_FEAST`, `CARNIVAL` (`crow_carnival`), `YOTG`, `YOTV`, `YOTP`, `YOTC`, `YOTB`, `YOT_CATCOON`, `YOTR`, `YOTD`, `YOTS`, `YOTH` (plus legacy `lavaarena` / `quagmire` game modes). |
| **Stageplays** | `components/stageactingprop.lua`, `play_*.lua` | `charlie_stage_post` scans `stageactor`s within `5.5u`, validates matching `HEAD` + `BODY` costumes, selects the highest-cast act from `play_generalscripts` or mounted playbills (*The Doll*, *The Veil*, *The Vault*, *The Princess*), and runs coroutine `DoLines()` choreography with narrator birds, stage lighting, and boss/loot finales. |

# Combat, Planar Damage, and Armor Mitigation Pipeline

DST splits every hit into two independent channels -- **Physical (`damage`)** and **Special / Planar (`spdamage`)**
(`scripts/components/combat.lua`, `spdamageutil.lua`, `planardamage.lua`, `planarentity.lua`, `inventory.lua`,
`health.lua`) -- keeping them separate through armor durability and `PlanarEntity` dampening before recombining into
`Health:DoDelta`.

![Physical vs Planar Damage and 13-Step Mitigation Pipeline](../assets/combat-damage-pipeline.svg)

## Outgoing Damage Split (`Combat:DoAttack` -> `Combat:CalcDamage`)

```text
elec_mult    = 1.5 + 1.0 * target:GetWetMultiplier()  -- [1.5 .. 2.5] if electric & not insulated
phys_mult    = basemult * extmult * typemult * elec_mult * playermult * pvpmult * custommult
phys_out     = (base_dmg * phys_mult + flat_bonus) * instancemult
spdamage_out = SpDamageUtil.ApplyMult(raw_spdamage, typemult * pvpmult * customspmult)
```

- **Crucial Channel Rule**: Survivor `damagemultiplier` (`basemult`: Wendy `0.75x`, Wes `0.75x`, Wigfrid `1.25x`),
  Wolfgang `mightiness` / buff `externaldamagemultipliers`, electric wet scaling, and `playerdamagepercent`** do NOT
  scale `spdamage` (planar damage)**! Only `damagetypebonus` (Lunar/Shadow alignment bonuses), `pvp_damagemod`, and
  `customspdamagemultfn` (Wendy's Vex) scale `spdamage`.
- **Mounted Override & Reflection**: Riding a mount substitutes the **mount's** base damage, multipliers, and saddle
  bonus. `CalcReflectedDamage` is sampled from victim `damagereflect` + shields **before** armor breaks, then dealt
  back after target/AoE resolution finishes.

## Exact 13-Step Incoming Mitigation Order (`Combat:GetAttacked_Internal`)

| Step | Component / Hook | Physical `damage` Effect | Special `spdamage` (`planar`) Effect |
| ---: | --- | --- | --- |
| 1 | Death & Redirect (`redirectdamagefn`) | Aborts if dead; captures redirect target (mount / shield parry). | Same. |
| 2 | Tough / Recoil (`ShouldRecoil`) | Dampens or zeroes `damage`, sets `blocked = true`. | Unchanged. |
| 3 | Dodge (`attackdodger:CanDodge`) | Zeroes `damage = 0` and fires `Dodge()`. | Zeroes `spdamage = nil`. |
| 4 | Undefended Planar FX | None. | Spawns `planar_hit_fx` if `planarentity` attacker hits victim without `planardefense`. |
| 5a | Gear `resistance` (e.g. Bone Armor) | **Short-circuits to `0` (0 durability lost)**. | **Short-circuits to `nil`**. |
| 5b | Gear `damagetyperesist` | Multiplies `damage * equip_typemult` (alignment armor). | Multiplies `spdmg * equip_typemult`. |
| 5c | **Max-Absorption Physical Armor** | `abs_pct = max_i(armor_i:GetAbsorption())` (Helmet 80% + Suit 80% = **80%**, never 96%!). `damage = damage * (1 - abs_pct)`; durability loss splits proportionally across armors. | Passed to Step 5d. |
| 5d | **Equal-Split Gear `planardefense`** | Adds absorbed planar points **1:1** onto each defending armor's durability loss! | Iteratively splits `spdmg / active_defenders` across equipped `planardefense` items. |
| 6 | Saddle Mitigation (`saddler`) | Scales `damage * saddle_typemult * (1 - saddle_abs)`. | Scales by `saddle_typemult`, subtracts flat saddle `planardefense`. |
| 7 | Entity `damagetyperesist` & `externaldamagetakenmultipliers` | `damage = damage * ent_typemult * ext_taken_mult` *(Note: `combat.lua:648-651` applies `ent_typemult` twice when `conditionexternaldamagetakenmultipliers` is active)*. | Saved `ent_typemult` applied at Step 11. |
| 8 | Invincibility Gate | Aborts if `health:IsInvincible()` or both channels are 0. | Same. |
| 9 | Flat `bonusdamagefn` | If `damage > 0`: `damage = damage + ent_typemult * bonusfn()`. | Skipped if physical `damage == 0`. |
| 10 | **`PlanarEntity` Physical Dampening** | If victim has `planarentity` (Thralls/Rift bosses) & `damage > 0`: **`damage = (sqrt(4 * damage + 64) - 8) * 4`** (e.g. `34 -> 18.9`, `68 -> 33.1`, `100 -> 45.7`). | Bypasses square-root dampening completely! |
| 11 | Intrinsic `planardefense` & Merge | Recombines channels: **`final_dmg = damage + ent_typemult * sum(spdamage)`**. | Subtracts entity's own `planardefense` before merge. |
| 12 | **`Health:DoDelta(-final_dmg)`** | Checks Wanda `oldager` redirect -> applies innate `(1 - absorb)` & flat `externalreductionmodifiers` -> WX-78 `wx78_shield` -> `-maxdamagetakenperhit` cap -> clamps HP & fires `"death"` / `"entity_death"`. | Merged into `final_dmg`. |
| 13 | Redirect & Combat Events | Forwards hit if redirected; pushes `"attacked"` / `"onhitother"` (or `"blocked"`). | Included. |

## Projectiles, Explosives, and AoE Sweeps

| Archetype | Modules | Mechanics |
| --- | --- | --- |
| **Linear / Homing Projectile** | `components/projectile.lua` | Drives `Physics:SetMotorVel(speed, 0, 0)`, invokes `attacker.components.combat:DoAttack(..., ignorehitrange=true)` on impact, auto-misses 2s after entity sleep. |
| **3D Ballistic Projectile** | `components/complexprojectile.lua` | Solves parabolic arc under `gravity = -9.81`, inherits moving boat velocity, triggers `onhitfn` when `y <= 0.05`. |
| **Stack-Scaled Explosive** | `components/explosive.lua` | Scales `explosivedamage * stacksize * typemult * (1 - explosiveresist)` and `spdamage * stacksize`, damages workables, ignites burnables. |
| **Circular / Capsule AoE** | `aoeweapon_base.lua`, `aoeweapon_leap.lua`, `aoeweapon_lunge.lua` | Suppresses `areahitrange` & weapon wear across circle (`DoLeap`) or segment capsule (`DoLunge`), breaks workables, hits each hostile once, flings ground items. |

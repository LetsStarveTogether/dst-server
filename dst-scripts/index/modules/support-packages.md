# Support Packages Module Map

This page provides a **100% file-by-file breakdown** of the smaller directories under `scripts/`: `util/` (11),
`behaviours/` (29), `scenarios/` (50), `languages/` (15), `cameras/` (1), `nis/` (2), `tools/` (2), and `.github/`
(1) -- **111 tracked files** in total.

## Utility Modules

| File | Primary Export | Responsibility |
| --- | --- | --- |
| `util/emoji.lua` | `GetWordPredictionDictionary` | Checks `EMOJI_ITEMS` ownership and builds `:emoji:` -> UTF-8 PUA completion maps. |
| `util/hitbox.lua` | `HitBox` | 2D XZ compound geometric collider (circles, triangles, rects) with `DebugRender` drawing. |
| `util/pool.lua` | `Pool` | Reuses objects through creation, restart and recycling callbacks. |
| `util/profanityfilter.lua` | `ProfanityFilter` | `smallhash` exact-word and `DecodeKleiData` loose-substring profanity matcher. |
| `util/savedata.lua` | `SaveData` | Persistent-string wrapper over `DataDumper` + `RunInSandbox` with `_dev` branch suffixing. |
| `util/screenshotter.lua` | `TheScreenshotter` | Single-flight wrapper over `TheSim:RequestScreenshot()` and `OnScreenshotReady()`. |
| `util/sourcemodifierlist.lua` | `SourceModifierList` | `(source, key)`-indexed `multiply` / `additive` / `boolean` aggregator with `"onremove"` auto-cleanup. |
| `util/textcompleter.lua` | `TextCompleter` | Up/Down command history, delimiter suggestions, and live `_G` Lua Tab-reflection for console/chat. |
| `util/tickrate.lua` | `TickRate` | Measures packet or update intervals in simulation ticks and seconds over a sliding window. |
| `util/weighted_list.lua` | `weighted_list` | Flat interleaved `[weight, item, ...]` random choice and highest-weight pop container. |
| `util/wordpredictor.lua` | `WordPredictor` | Cursor-aware delimiter word completion engine backing `WordPredictionWidget`. |

## AI Behaviour Nodes

Every module in `scripts/behaviours/` subclasses `BehaviourNode` (`scripts/behaviourtree.lua`);
`scripts/brains/braincommon.lua` composes them into reusable subtrees.

| File | Class | Key Parameters | Driven Mechanism & Completion Rule |
| --- | --- | --- | --- |
| `approach.lua` | `Approach` | `(inst, target, dist, canrun)` | `LocoMotor:GoToPoint`; `SUCCESS` on same platform within `dist`. |
| `attackwall.lua` | `AttackWall` | `(inst)` | Stops locomotor and calls `combat:TryAttack` on `"wall"` in `+-30 deg` forward cone. |
| `avoidelectricfence.lua` | `AvoidElectricFence` | `(inst)` | Listens to `"startelectrocute"`, drops target, runs along summed fence repulsion angle. |
| `avoidlight.lua` | `AvoidLight` | `(inst)` | Walks `180 +- 30 deg` away from `LightWatcher:GetLightAngle()` with brief dark pauses. |
| `beargeroffscreen.lua` | `BeargerOffScreen` | `(inst)` | Teleports `Transform` 10m every 3s along topology hull, smashing trees and dropping `furtuft`. |
| `chaseandattack.lua` | `ChaseAndAttack` | `(inst, max_chase, give_up, max_atk, ...)` | `GoToPoint` -> `FacePoint` -> `combat:TryAttack`; `SUCCESS` on kill/cap, `FAILED` on timeout/range. |
| `chaseandattackandavoid.lua` | `ChaseAndAttackAndAvoid` | `(inst, avoidfn, avoid_dist, ...)` | `ChaseAndAttack` with `45 deg` perpendicular waypoint deflection around an obstacle entity. |
| `chaseandram.lua` | `ChaseAndRam` | `(inst, max_chase, give_up, max_charge, ...)` | Locks `ram_angle` (`"ChaseAndRam"` tag), charges via `RunInDirection` inside `<= 60 deg` cone. |
| `chattynode.lua` | `ChattyNode` | `(inst, chatlines, child, delay, ...)` | Decorator firing periodic `talker` / `npc_talker` lines while `child` stays `RUNNING`. |
| `controlminions.lua` | `ControlMinions` | `(inst)` | Lureplant director dispatching `HARVEST`/`PICK`/`PICKUP` `BufferedAction`s to idle eyeplants. |
| `doaction.lua` | `DoAction` | `(inst, getactionfn, name, run, timeout)` | Core action leaf: `locomotor:PushAction(action, run)` tracking `onsuccess`/`onfail` callbacks. |
| `faceentity.lua` | `FaceEntity` | `(inst, getfn, keepfn, timeout, alert)` | Stops locomotor, enters `"alert"` SG state if idle, rotates toward target while `keepfn` holds. |
| `findclosest.lua` | `FindClosest` | `(inst, see_dist, safe_dist, tags, ...)` | Queries closest tag-matched entity and runs to `0.98 * safe_dist`. |
| `findfarmplant.lua` | `FindFarmPlant` | `(inst, action, wantsstressed, ...)` | Pushes tend/interact `BufferedAction` on nearby `farmplantstress` crops (Fruit Fly / summons). |
| `findflower.lua` | `FindFlower` | `(inst)` | Finds uncontested `"flower"` within 30m and pushes `ACTIONS.POLLINATE`. |
| `findlight.lua` | `FindLight` | `(inst, see_dist, safe_dist)` | Approaches nearest `"lightsource"` within `see_dist` to `safe_dist`. |
| `follow.lua` | `Follow` | `(inst, target, min_d, targ_d, max_d, ...)` | 3-zone band: backs off below `min_d`, approaches above `max_d`, `FAILED` when already inside band. |
| `leash.lua` | `Leash` | `(inst, home, max_dist, return_dist, run)` | Returns to `home` when outside `max_dist` until inside `return_dist` (`SUCCESS`). |
| `leashandavoid.lua` | `LeashAndAvoid` | `(inst, avoidfn, avoid_dist, home, ...)` | `Leash` tether hysteresis combined with lateral obstacle deflection. |
| `minperiod.lua` | `MinPeriod` | `(inst, minperiod, immediate, child)` | Cooldown decorator returning `FAILED` for `minperiod` seconds after `child` succeeds. |
| `panic.lua` | `Panic` | `(inst)` | Picks random `0..360 deg` `RunInDirection` every `0.25..0.5s` (wrapped by `WhileNode`). |
| `panicandavoid.lua` | `PanicAndAvoid` | `(inst, avoidfn, avoid_dist)` | `Panic` with continuous angular deflection away from `avoidtarget`. |
| `runaway.lua` | `RunAway` | `(inst, hunterparams, see_d, safe_d, ...)` | Flees `180 deg` from matching hunter (or `homeseeker:GoHome`) until `> safe_d`. |
| `runtodist.lua` | `RunToDist` | `(inst, hunterparams, safe_d, ...)` | Kiting variant moving to exact radius `safe_d` from hunter (`wx78_possessedbody`). |
| `stalkerchaseandattack.lua` | `StalkerChaseAndAttack` | `(inst, avoidfn, ...)` | 10-line compatibility subclass of `ChaseAndAttackAndAvoid` with `avoid_dist = 6`. |
| `standandattack.lua` | `StandAndAttack` | `(inst, findnewtargetfn, timeout)` | Stationary `locomotor:Stop()` + `FacePoint` + `combat:TryAttack()` loop (turrets, AG Phase 1). |
| `standstill.lua` | `StandStill` | `(inst, startfn, keepfn)` | Holds `locomotor:Stop()` every `0.5s` while `keepfn` remains true. |
| `useshield.lua` | `UseShield` | `(inst, dmg, shieldtime, ...)` | Pushes `"entershield"` after damage/projectile/fire threshold and `"exitshield"` after `shieldtime`. |
| `wander.lua` | `Wander` | `(inst, home, max_dist, times, ...)` | Alternates idle waits and walkable/swimmable random offset walks (tethered to `max_dist`). |

## Set-Piece Scenarios

Executed by `components/scenariorunner.lua` during `PopulateWorld` (or on `"resetruins"` / runtime layout
placement). Scripts with **only `OnCreate`** run once and immediately remove `scenariorunner`; scripts with
**`OnLoad`** re-attach event traps on every world load until `ClearScenario()` fires.

| Category | Count | Files & Runtime Behaviour |
| --- | ---: | --- |
| **Shared Helpers** | **2** | `chestfunctions.lua` (`AddChestItems`, 66% luck-rolled `OnOpenChestTrap`), `chest_openfunctions.lua` (5 labyrinth trap effects: sanity/hunger/health/drop/spiders). |
| **One-Shot Chest Loot** (`OnCreate` only) | **18** | `archive_cookpot`, `chest_cave`, `chest_cavefood`, `chest_cavesupplies`, `chest_crafting`, `chest_food`, `chest_minotaur` (guaranteed `atrium_key`), `chest_presummer`, `chest_random_good`, `chest_tools`, `chest_totaldarkness_start`, `chestloot_checkmate_light`, `chestloot_checkmate_magic`, `chestloot_checkmate_refined`, `chestloot_checkmate_rot`, `container_giveloot`, `sunkenchest_oceanmonument`, `tacklecontainer_fishing`. |
| **One-Shot Pack Loot** (`OnCreate` only) | **2** | `packloot_nightmare`, `packloot_winter_start_medium`. |
| **Trapped Containers** (`OnLoad` persistent) | **14** | `chest_abandonedboat` (monkeys/ghost/sink), `chest_bees`, `chest_explosion`, `chest_foodspoil` (50% rot), `chest_ghosts`, `chest_insanity` (32 sanity rocks), `chest_labyrinth`, `chest_labyrinth_mimic` (33% `itemmimic`), `chest_summer` (forces summer), `chest_terrarium`, `chest_terrarium_fire`, `chest_terrarium_pigs` (werepigs), `chest_winter` (forces winter), `icebox_summer`. |
| **Prop & Item Ambushes** (`OnLoad` persistent) | **7** | `eyebone_ghost`, `gift_surprise` (Winter's Feast Treeguard ambush), `graveyard_ghosts`, `magic_pumpkin` (oversized pumpkin + crows), `sleepingspider_spiderambush`, `staff_hounds` (sleeping hound ring), `statue_enemywave` (clockwork wave). |
| **Entity & World Mutators** | **7** | `camera_maxwellthrone`, `damagewalls` (up to 75% wall damage), `item_degrade` (40-60% fuel), `lightonfire`, `newgameplus` (upgrades all `spiderden`s), `random_damage` (10-75% durability/freshness), `wes_enemywave` (statue clockwork ambush). |

## Camera, Cinematics, Tools, and Languages

| Directory | Files | File Breakdown |
| --- | ---: | --- |
| `scripts/cameras/` | **1** | `followcamera.lua` -- `FollowCamera` (`TheCamera`): spherical 3D camera (`FOV=35`, surface dist `15..50` / cave `15..35`), 45-deg snap or analog heading, `screenoffsetstack`, `CameraShake`, and FMOD 3D listener updates. |
| `scripts/nis/` | **2** | `maxwellintro.lua` (legacy single-player Maxwell intro sequence); `xbnyn.lua` (**18.9 KB precompiled Lua 5.1 `LuaQ` bytecode** ROT13 `"koala"` Wagstaff/Maxwell ARG Easter-egg terminal animation). |
| `scripts/tools/` | **2** | `generate_worldgenoverride.lua` (emits a documented `worldgenoverride.lua` template from `map/customize` and `map/levels`); `getmissingstrings.lua` (offline QA audit diffing `PREFABFILES` against survivor `speech_*.lua`). |
| `scripts/languages/` | **15** | `loc.lua` (`LOCALE` table + `SwapLanguage`), `language.lua` (boot locale loader), `strings.pot` (447k-line Gettext template), and **12 `.po` catalogs**: `chinese_s.po`, `chinese_t.po`, `french.po`, `german.po`, `italian.po`, `japanese.po`, `korean.po`, `polish.po`, `portuguese_br.po`, `russian.po`, `spanish.po`, `spanish_mex.po`. |
| `scripts/.github/` | **1** | `.github/workflows/update.yml` -- Submodule repository CI workflow syncing upstream DST script builds. |

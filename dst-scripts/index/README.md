# DST Scripts Architecture Index

Structured architectural map of the Don't Starve Together Lua source tree (`dst-scripts/scripts`) for **AI agents**
and **human engineers**. All `scripts/...` paths and commands in this index are relative to the parent
`dst-scripts/` directory.

| Snapshot Property | Value |
| --- | --- |
| Indexed Game Build | **`768999`** (`git -C scripts rev-parse --short=8 HEAD` -> `33d03c1f`, 2026-12-22) |
| Source Scale | **4,134 tracked files** (**4,119 `.lua` modules**, ~1.47M lines + **15** `.po`/`.pot`/`.vdf`/`.yml` files) |
| Game bundle | The 4,133 files in `scripts.zip` match the checkout. The additional tracked file is `.github/workflows/update.yml`. |
| Host Coupling | `crates/dst-worldgen` (offline generation & codec) + `resources/lua/` (`-cloudserver` FD 3/4 driver) |

![DST Lua Scripts Architecture Overview](assets/architecture-overview.svg)

## Two-Layer Index Map

This index is organized **bottom-up**: **Layer 0 (`modules/`)** classifies every directory and file across all 4,134
tracked files without raw `ls` dumps, and **Layer 1 (`runtime/`.. `frontend/`)** synthesizes cross-file runtime
protocols, state machines, and mathematical pipelines.

```mermaid
flowchart BT
    M["Layer 0: modules/ (4,134 Files)\nroot-scripts | support-packages | components\nprefabs | ai | map | ui catalogs"]

    R["runtime/\nDual VMs, 30 Hz Loop,\nSaves, NetVars/RPC,\ndst-server FD 3/4 Bridge"]
    E["entities/\nEntityScript, SourceModifierList,\n3-Tier Replicas & Classifieds,\n308 Actions & 3 Topologies"]
    A["ai/\nSGManager 4-Bucket FSM,\nSGwilson_client Lag Sync,\nBrainManager & 22 BT Nodes"]
    W["world/\n12-Stage Worldgen Pipeline,\n16-Bit Tiles & Bitmask Mazes,\nForest/Cave/Rifts/Virtual Rooms"]
    G["gameplay/\n19 Survivors & 32-Bit Skills,\n13-Step Physical/Planar Combat,\nCrock Pot, Nutrients, Boats"]
    F["frontend/\nTheInput -> FrontEnd Focus,\nPlayerHud & Crafting UI Flow,\nTUNING, .po, Skins & Shaders"]

    M --> R & E & A & W & G & F
```

| Directory | Layer | Scope & Visual Artifacts |
| --- | --- | --- |
| [`modules/`](modules/README.md) | Layer 0 | Complete census of all **4,134 files**: [224 Root Scripts](modules/root-scripts.md), [111 Support Files](modules/support-packages.md) (`util`, `behaviours`, `scenarios`, `languages`), [836 Components](modules/components.md), [1,637 Prefabs](modules/prefabs.md), [465 AI Files](modules/ai-catalog.md), [447 Map Files](modules/map-catalog.md), [414 UI Files](modules/ui-catalog.md). |
| [`runtime/`](runtime/README.md) | Layer 1A | [Dual VMs & Boot](runtime/boot-and-vms.md), [30 Hz Loop & Schedulers](runtime/loop-and-schedulers.md) ([SVG](assets/frame-and-tick-loop.svg)), [C++ Bridges & Persistence](runtime/engine-and-persistence.md), [NetVars, RPCs & Shards](runtime/networking-and-rpc.md), [Mods & `dst-server` Bridge](runtime/mods-and-host-bridge.md). |
| [`entities/`](entities/README.md) | Layer 1B | [EntityScript & Components](entities/entity-and-components.md), [3-Tier Replication & Classifieds](entities/replication-and-classifieds.md) ([SVG](assets/network-sync-topology.svg)), [Action Pipeline & 3 Topologies](entities/action-pipeline.md). |
| [`ai/`](ai/README.md) | Layer 1C | [StateGraph Engine & `CommonStates`](ai/stategraphs.md), [`SGwilson` vs `SGwilson_client` Lag Sync](ai/client-prediction-sg.md), [Brains, Behaviour Trees & Tick Order](ai/brains-and-bt.md). |
| [`world/`](world/README.md) | Layer 1D | [12-Stage Worldgen Pipeline](world/worldgen-pipeline.md) ([SVG](assets/worldgen-pipeline.svg)), [16-Bit Tiles, Layouts & Retrofits](world/tiles-layouts-retrofits.md), [Live Forest/Cave, Rifts & Virtual Rooms](world/live-world-and-caves.md). |
| [`gameplay/`](gameplay/README.md) | Layer 1E | [19 Survivors & Skill Trees](gameplay/characters-and-skills.md), [13-Step Physical/Planar Combat](gameplay/combat-and-damage.md) ([SVG](assets/combat-damage-pipeline.svg)), [Vitals, Cooking & Soil Nutrients](gameplay/survival-food-farming.md), [Crafting, Boating & Factions](gameplay/crafting-boating-factions.md). |
| [`frontend/`](frontend/README.md) | Layer 1F | [Input Precedence, Screen Stack & HUD](frontend/input-screens-hud.md), [TUNING, Gettext, Skins, Scrapbook & Shaders](frontend/data-skins-media.md). |

## Agent Task Router

Jump straight to the governing guide and source anchor instead of broad-grepping 1.47M lines of Lua:

| Task / Investigation Goal | Read First | Primary `scripts/` Anchors |
| --- | --- | --- |
| Debug or update `crates/dst-worldgen` RNG / tile / entity parity | [Worldgen Pipeline](world/worldgen-pipeline.md), [Tiles & Layouts](world/tiles-layouts-retrofits.md) | `worldgen_main.lua`, `prefabswaps.lua`, `map/storygen.lua`, `map/forest_map.lua`, `map/ocean_gen.lua` |
| Extend `dst-server` RPCs, snapshots, rollback, or telemetry hooks | [Mods & Host Bridge](runtime/mods-and-host-bridge.md), [Engine & Persistence](runtime/engine-and-persistence.md) | `globalvariableoverrides.lua`, `mainfunctions.lua` (`SaveGame`), `shardindex.lua`, `networking.lua` |
| Trace server-pause behavior, timers, or RPC tick ordering | [Loop & Schedulers](runtime/loop-and-schedulers.md), [Networking & RPC](runtime/networking-and-rpc.md) | `update.lua`, `scheduler.lua`, `networkclientrpc.lua` (`HandleRPCQueue` / `TickRPCQueue`) |
| Inspect entity state sync, private HUD netvars, or stack previews | [Replication & Classifieds](entities/replication-and-classifieds.md), [Prefabs Map](modules/prefabs.md) | `entityreplica.lua`, `entityscriptproxy.lua`, `components/*_replica.lua`, `prefabs/*_classified.lua` |
| Trace click/controller input -> movement prediction -> action execution | [Action Pipeline](entities/action-pipeline.md), [Client Prediction SG](ai/client-prediction-sg.md) | `componentactions.lua`, `components/playercontroller.lua`, `stategraphs/SGwilson_client.lua` |
| Analyze mob AI preemption, stun-locks, or multi-phase boss swaps | [StateGraphs](ai/stategraphs.md), [Brains & BT](ai/brains-and-bt.md), [AI Map](modules/ai-catalog.md) | `stategraph.lua`, `stategraphs/commonstates.lua`, `brain.lua`, `behaviourtree.lua`, `behaviours/*.lua` |
| Verify combat damage, armor stacking, planar defense, or Wanda/WX HP | [Combat & Damage](gameplay/combat-and-damage.md), [Survivors](gameplay/characters-and-skills.md) | `components/combat.lua`, `components/inventory.lua`, `components/planarentity.lua`, `components/health.lua` |
| Check Cave weather, Acid Rain, Ruins reset, Rifts, or Vault/Charlie rooms | [Live World & Caves](world/live-world-and-caves.md) | `prefabs/cave*.lua`, `components/caveweather.lua`, `prefabs/atrium_gate.lua`, `components/virtualroomset.lua` |
| Look up crafting recipes, Crock Pot priority, crop nutrients, or skins | [Crafting & Boating](gameplay/crafting-boating-factions.md), [Survival & Farming](gameplay/survival-food-farming.md), [Data & Skins](frontend/data-skins-media.md) | `recipes.lua`, `cooking.lua`, `components/farming_manager.lua`, `prefabskins.lua`, `tuning.lua` |

## Ten Non-Obvious DST Runtime Invariants

| # | Invariant / Sharp Edge | Source Location |
| ---: | --- | --- |
| 1 | **`DoTaskInTime(0, fn)` never runs synchronously**: `GetTargetTick` clamps `wakeuptick >= now_tick + 1`. | `scripts/scheduler.lua:262` |
| 2 | **`scripts/json.lua` is non-compliant & unsafe**: `json.encode` escapes `\'` (invalid RFC 8259); `json.decode` evaluates primitives via `loadstring` (`dst-server` uses `dst_server/wire.lua`). | `scripts/json.lua` |
| 3 | **`PrefabSwaps.SelectPrefabSwaps` runs BEFORE `level:ChooseTasks`**: alters RNG state prior to task shuffling. | `scripts/worldgen_main.lua:394` |
| 4 | **`SGManager:Update(i)` runs BEFORE `BrainManager:Update(i)`**: drains `animover` -> `idle` so AI sees fresh state on the same tick. | `scripts/update.lua:288-292` |
| 5 | **Entity sleep/limbo destroys `inst.brain = nil`**: wake/scene-return allocates a fresh `self.brainfn()` instance (whereas `StopBrain(reason)` ref-counts without nil-ing). | `scripts/entityscript.lua:1104-1172` |
| 6 | **`RemoveComponent` swaps tag `_cmp` -> `__cmp`**: hides `inst.replica[cmp]` while keeping C++ netvar layout intact. | `scripts/entityreplica.lua` |
| 7 | **Physical armor takes `max_i(absorption)` (never multiplicative)**: two 80% pieces block 80% and split durability loss 50/50. | `scripts/components/inventory.lua` (`ApplyDamage`) |
| 8 | **Planar `spdamage` ignores character `damagemultiplier` & Wolfgang `mightiness`**: scales only with alignment `damagetypebonus`, PvP, and Wendy's Vex; bypasses `PlanarEntity` `(sqrt(4d+64)-8)*4` dampening. | `scripts/components/combat.lua` (`CalcDamage`, `GetAttacked_Internal`) |
| 9 | **`StaticUpdate` runs `OnStaticUpdate(0)` ONLY while `IsServerPaused()`**: during unpaused play, `StaticUpdate` only ticks `staticScheduler` and `TickRPCQueue()`. | `scripts/update.lua:128-156` |
| 10 | **`WorldRollbackFromSim(count)` adds `+1` if `< 30s` since last autosave**: prevents rolling back onto a snapshot that just fired. | `scripts/networking.lua:670` |

## Submodule Upgrade Audit Playbook

After updating the submodule to the commit pinned by the parent repository, run these checks from `dst-scripts/`.

```sh
# 1. Inspect new build version and changed/added/deleted Lua files since 33d03c1f
git -C scripts log -1 --format='%H %as %s'
git -C scripts diff --stat 33d03c1f..HEAD
git -C scripts diff --diff-filter=ADR --name-status 33d03c1f..HEAD

# 2. Recompute directory file census for modules/README.md and root README.md
git -C scripts ls-files | wc -l
git -C scripts ls-files '*.lua' | wc -l

# 3. Validate Markdown lint, relative links, heading fragments, and SVG XML across index/
uv run --locked rumdl check index
```

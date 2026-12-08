# Entity Model and Component Lifecycle

Every simulated object in DST is a C++ `Entity` userdata allocated by `TheSim:CreateEntity()` and wrapped by Lua
`EntityScript` (`scripts/entityscript.lua`, registered globally in `Ents[GUID]`). `EntityScript` owns component
attachment, C++ tag forwarding, symmetric event graphs, timers, sleep/limbo transitions, and two-pass persistence.

## `EntityScript` Runtime Containers (`scripts/entityscript.lua`)

| Field | Structure | Architectural Role |
| --- | --- | --- |
| `entity` / `GUID` | C++ userdata / `uint` | Engine entity handle and session-local key in `Ents[GUID]` (**not** preserved across save/load). |
| `components` | `{ [name] = cmp }` | Authoritative Lua component instances (guarded by `lower_components_shadow` against case collisions). |
| `replica` | `{ _ = {}, inst = self }` | Client-visible `*_replica` container gated via metatable `ValidateReplicaComponent` (`HasTag("_"..k)`). |
| `actioncomponents` | `{ byte_id, ... }` | 1-based IDs from `ACTION_COMPONENT_IDS` (`1..221`), mirrored to clients via `actionreplica.actioncomponents`. |
| `event_listeners` | `{ [ev] = { [listener] = {fn} } }` | Outgoing callbacks listening to events pushed on **this** entity. |
| `event_listening` | `{ [ev] = { [source] = {fn} } }` | Reverse index of every external `source`**this** entity listens to (enables $O(\text{degree})$ cleanup on `Remove()`). |
| `worldstatewatching` | `{ [var] = { fn, ... } }` | Tracks entity and component `WatchWorldState` subscriptions registered on `TheWorld.components.worldstate`. |
| `pendingtasks` | `{ [Periodic] = true }` | Active `DoTaskInTime` / `DoPeriodicTask` / `DoStatic*` handles auto-cancelled on `Remove()`. |
| `sg` / `brain` / `brainfn` | `StateGraphInstance` / `Brain` / `Class` | Active FSM (`sg`) and live AI `brain` (destroyed to `nil` during sleep/limbo and rebuilt from `brainfn` on wake). |

## Tags, Events, Limbo, Sleep, and Removal Boundaries

- **C++-Backed Tags (`AddTag`, `HasTag`, `HasTags`, `HasOneOfTags`)**: Stored inside C++ `cEntity`, which means tags
  **replicate automatically to clients** with zero Lua netvars, accelerate native
  `TheSim:FindEntities(x, y, z, r, must, cant, oneof)` spatial queries, and advertise replica presence (`"_health"`,
  `"_combat"`) and SG flags (`"busy"`, `"idle"`, `"INLIMBO"`).
- **Mutation-Safe Event Dispatch (`PushEvent` vs `PushEventImmediate`)**: `PushEvent` snapshots
  `event_listeners[event]` into a scratch array before firing callbacks synchronously, invokes `brain:PushEvent`
  immediately, and **buffers** StateGraph events in `SGManager.haveEvents` (stamping
  `data.state = sg.currentstate.name`). `PushEventImmediate` bypasses the SG buffer.

| Transition | Trigger | Brain Effect | StateGraph Effect | Physics / Scene / Persistence |
| --- | --- | --- | --- | --- |
| **Limbo** (`RemoveFromScene` / `ReturnToScene`) | Entering/leaving inventory or container | Destroys `self.brain = nil` (`_braindisabled = true`); recreates on exit | `sg:Stop()` (removes from `SGManager`); `sg:Start()` on exit | Adds `"INLIMBO"`, hides, pauses `AnimState`, deactivates `Physics` & `Light`; persists inside holder. |
| **Entity Sleep** (`OnEntitySleep` / `OnEntityWake`) | C++ active-area culling around players | Destroys `self.brain = nil`; re-instantiates `self.brainfn()` on wake | `SGManager:Hibernate(sg)`; `SGManager:Wake(sg)` on wake | Stays in world scene & spatial queries; `cmp:OnEntitySleep()` / `OnEntityWake()` fire. |
| **Removal** (`EntityScript:Remove()`) | Death/consumption/despawn | Removed from `BrainManager`; threads killed | Removed from `SGManager` | Fires `"onremove"`**first**, strips watchers/events/tasks, calls `cmp:OnRemoveEntity()`, recursively removes `children`, detaches `platformfollowers`, `persists = false`, `entity:Retire()`. |

## `AddComponent` Execution Order and Update Tiers

```mermaid
flowchart LR
    Check["1. Shadow Check\nlower_components_shadow"]
    Load["2. LoadComponent\nrequire('components/'..name)\ninject WatchWorldState"]
    Check --> Load
    Load --> Rep["3. ReplicateComponent FIRST!\nAddTag('_'..name)\nconstruct replica._[name]"]
    Rep --> Ctor["4. Construct cmp(self)\nClass property setters can\nimmediately write to replica!"]
    Ctor --> Post["5. Mod PostInit\nComponentPostInit fns"]
    Post --> Act["6. RegisterComponentActions\nappend ID to actioncomponents\nsync net_bytearray"]
```

*(Note: `RemoveComponent(name)` calls `cmp:OnRemoveFromEntity()`, strips `"_"..name`, and adds `"__"..name` so the
replica hides from `inst.replica[name]` while keeping its netvar slots alive for future re-addition.)*

| Update Tier | Registration Call | Callback & Frequency | Server-Pause Behavior |
| --- | --- | --- | --- |
| Sim Update | `inst:StartUpdatingComponent(cmp)` | `cmp:OnUpdate(dt)` (30 Hz `Update`) | Frozen while paused |
| Paused Static Update | `inst:StartUpdatingComponent(cmp, true)` | `cmp:OnStaticUpdate(0)` (`StaticUpdate`) | Runs **only** while paused (`dt = 0`) |
| Class Batch Update | `RegisterStaticComponentUpdate(cls, fn)` | `fn(dt)` once per `Update` before entities | Frozen while paused |
| Wall Frame Update | `inst:StartWallUpdatingComponent(cmp)` | `cmp:OnWallUpdate(dt)` (`WallUpdate`) | Runs every render/wall frame |
| Post-Update | `updatelooper:AddPostUpdateFn(fn)` | `fn()` in `PostUpdate` after SG/Brain/FX | Skipped when paused |

## `SourceModifierList` Aggregation Pattern (`scripts/util/sourcemodifierlist.lua`)

Used **117 times** across `scripts/components/` (`combat.externaldamagemultipliers`,
`health.externalabsorbmodifiers`, `hunger.burnratemodifiers`, `fueled.rate_modifiers`,
`inventory.isexternallyinsulated`) to avoid brittle manual multiplier bookkeeping:

- **Three combinators**: `SourceModifierList.multiply` (`base = 1`, `a * b`), `SourceModifierList.additive`
  (`base = 0`, `a + b`), and `SourceModifierList.boolean` (`base = false`, `a or b`).
- **Two-level `(source, key)` slots + auto-cleanup**: One `source` (an `EntityScript` or string) can stack multiple
  named `key` modifiers. Whenever `source` is an `EntityScript`, `SetModifier` subscribes to `"onremove"` on
  `source`, automatically purging its modifiers, caching the updated aggregate for $O(1)$ `:Get()`, and firing
  `dirtycb`.

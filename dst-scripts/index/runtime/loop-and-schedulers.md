# Frame Loop, Schedulers, and OOP Primitives

DST separates simulation logic (**30 Hz fixed ticks**, `FRAMES = 1/30`) from rendering and network/UI servicing
(**variable wall frames**). Understanding which callbacks halt vs continue during `TheNet:IsServerPaused()` is
essential for server automation, UI authoring, and RPC causality.

![30 Hz Simulation Tick vs Static Tick vs Wall Frame Timeline](../assets/frame-and-tick-loop.svg)

## Per-Frame Callback & Server-Pause Execution Matrix (`scripts/update.lua`)

| Engine Callback | Runs While Paused? | Exact Internal Execution Order |
| --- | :---: | --- |
| **`WallUpdate(dt)`** | **Yes** (every render/host frame) | 1. `HandleRPCQueue()` (drains `RPC_Queue` up to one `tick` per sender via `RPC_Timeline`); 2. `HandleUserCmdQueue()` (drains slash/wheel commands); 3. `TheSim:SetActiveAreaCenterpoint(x, y, z)`; 4. `WallUpdatingEnts`: `cmp:OnWallUpdate(dt)` *(raw wall updaters run while paused; `UpdateLooper:OnWallUpdate` returns early if paused)*; 5. `TheMixer:Update(dt)` -> `TheCamera:Update(dt)` -> `TheInput:OnUpdate()` -> `TheFrontEnd:Update(dt)` -> `ShadeEffectUpdate(dt)` (unpaused only) |
| **`StaticUpdate(dt)`** | **Yes** (30 Hz `GetStaticTick()`) | 1. For each new `static_tick`: `RunStaticScheduler(i)` (`DoStaticTaskInTime` / `DoStaticPeriodicTask`); 2. `TickRPCQueue()` (clears `RPC_Timeline`, unlocking next tick's RPCs); 3. **Paused-only branch (`if TheNet:IsServerPaused()`)**: runs `StaticUpdatingEnts` (`cmp:OnStaticUpdate(0)`) and flushes `SGManager:UpdateEvents()` |
| **`Update(dt)`** | **No** (`assert(not paused)`) | For `tick > last_tick_seen`:; 1. `RunScheduler(i)` for each advanced sim tick `i`; 2. `StaticComponentUpdates` class callbacks; 3. `UpdatingEnts`: `cmp:OnUpdate(dt)` -> merges `NewUpdatingEnts` -> flushes `StopUpdatingComponents`; 4. For each advanced sim tick `i`: **`SGManager:Update(i)`** (timelines + `UpdateEvents()`) **then** **`BrainManager:Update(i)`** |
| **`PostUpdate(dt)`** | Guarded (skips if paused) | 1. `EmitterManager:PostUpdate()` (particle emitters; exits early if paused or `global_error_widget`); 2. `UpdateLooper_PostUpdate()` (`AddPostUpdateFn` callbacks) |
| **`PostPhysicsWallUpdate(dt)`** | **Yes** (on physics step) | `TheWorld.components.walkableplatformmanager:PostUpdate(dt)` (commits boat/platform entity followers) |
| **`LongUpdate(dt, ignore_player)`** | Fast-forward hook | Time-skip catch-up (`c_skip`, tent sleep, Virtual Room reload): runs `StaticComponentLongUpdates`, `ent:LongUpdate(dt)` across `Ents`, and `UpdateCamera`. |

## Cooperative Schedulers (`scripts/scheduler.lua`)

Two global `Scheduler` instances exist: **`scheduler`** (sim-tick bound, freezes on pause) and **`staticScheduler`**
(`isstatic = true`, runs during pause; used by UI `Widget` s and `dst-server` telemetry/presence timers).

```mermaid
flowchart LR
    API["EntityScript:DoTaskInTime(dt, fn)\nEntityScript:DoPeriodicTask(dt, fn)"]
    Formula["wakeuptick = max(\n  ceil((now + dt) / (1/30) - 0.0001),\n  now_tick + 1\n)"]
    API --> Formula
    Formula --> Bucket["scheduler.attime[wakeuptick][periodic] = true\ninst.pendingtasks[periodic] = true"]
    Fire["periodic:fn(inst, ...)\nReschedule if period & limit > 0\nElse task_finish removes pendingtasks"]
    Bucket -->|"OnTick(wakeuptick)"| Fire
    Remove["EntityScript:Remove()"] -->|"CancelAllPendingTasks()\nKillThreadsWithID(GUID)"| Bucket
```

| Primitive | Backing Class | Lifecycle & Key Invariants |
| --- | --- | --- |
| **Timer Callback** | `Periodic` | **Strict `n + 1` tick invariant**: `GetTargetTick` clamps `wakeuptick >= now_tick + 1`, so `DoTaskInTime(0, fn)`**always defers to the next tick** and never fires synchronously. Tracked in `inst.pendingtasks` and auto-cancelled on `inst:Remove()`. |
| **Coroutine Thread** | `Task` | Wraps `coroutine.create(fn)` via `StartThread(fn, id)` / `inst:StartThread(fn)`. Moves across `waking -> running -> waitingfortick[tick] \| hibernating \| dead`. Yield helpers: `Sleep(seconds)`, `Yield()`, `Hibernate()`, `WakeTask(task)`. Cleaned up by `KillThreadsWithID(inst.GUID)`. |

## OOP, Strict Globals, and Hot-Reload Foundations

| Module | Mechanism & Constraints |
| --- | --- |
| `scripts/strict.lua` | Installs `_G` metatable (`__STRICT = true`). Top-level chunks (`what == "main"`) and C++ (`"C"`) auto-declare globals; reads or writes of undeclared globals inside Lua functions throw immediately unless pre-declared via `global("Name")`. |
| `scripts/class.lua` | `Class(base, _ctor, props)` shallow-copies `base` methods into `c` and records inherited keys in `ClassRegistry[c]`. When `props` is omitted, instances use `c.__index = c` directly; when `props = { field = setter_fn }` is provided, values live in `obj._[field]` so `__newindex` fires `setter_fn(self, new, old)` on every assignment (driving automatic master -> replica sync). |
| `scripts/metaclass.lua` | Lua 5.1 ignores `__gc` and `__len` on plain tables. `MetaClass` allocates a 0-byte `newproxy(true)` userdata per instance, storing fields in its metatable (`metapairs` / `metaipairs` required for iteration). |
| `scripts/reload.lua` | `DoReload()` / `hotswap(modname)` compares `TheSim:GetFileModificationTime` against `RequiredFilesForReload`, re-requires modified scripts inside `xpcall`, mutates existing tables/metatables **in-place**, and runs `MonkeyPatchClasses()` via `ClassRegistry` so live instances inherit updated methods without restarting the VM. |

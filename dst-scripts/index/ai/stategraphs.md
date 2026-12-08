# StateGraph Runtime and `CommonStates`

`StateGraph` (`scripts/stategraph.lua`) is DST's finite-state animation and short-horizon action execution machine.
Every interactive creature, player, boat, portal, and animated workstation attaches a `StateGraphInstance`
(`inst.sg`) via `inst:SetStateGraph(name)`, scheduled globally by `SGManager` (`StateGraphWrangler`).

## `SGManager` Four-Bucket Zero-Idle-Cost Scheduler

Instead of polling every live entity on every 30 Hz tick, `SGManager` partitions `StateGraphInstance` objects across
three time buckets plus an event queue:

```mermaid
stateDiagram-v2
    [*] --> Updaters: GoToState / SetTimeout / OnEntityWake
    Updaters --> Updaters: k:Update() returns 0\n(has state.onupdate or timeline changed state)
    Updaters --> TickWaiters: k:Update() returns dt > 0\n(scheduled at next TimeEvent or timeout tick)
    Updaters --> Hibernaters: k:Update() returns nil\n(no onupdate, no remaining timeline, no timeout -> 0 CPU/tick!)
    TickWaiters --> Updaters: SGManager:Update(current_tick) wakes due bucket
    Hibernaters --> Updaters: GoToState / SetTimeout / OnEntityWake
    Updaters --> Hibernaters: OnEntitySleep(guid)

    state "haveEvents Queue (Drained at end of SGManager:Update & paused StaticUpdate)" as EvQ
    Hibernaters --> EvQ: inst:PushEvent stamps data.state = currentstate.name
    TickWaiters --> EvQ: inst:PushEvent
```

## `GoToState`, `UpdateState`, and State-Stamped Buffered Events

| Lifecycle Mechanism | Exact Execution Rules (`scripts/stategraph.lua`) |
| --- | --- |
| **`GoToState(name, params)`** (`lines 529-600`) | 1. Runs old `currentstate.onexit(inst, name)` (old `currentstate` and `statemem` are still intact!).; 2. Wipes `self.statemem = {}` (`self.mem` persists across states), updates `self.tags`, and mirrors **20 networked tags** (`SGTagsToEntTags`) onto `self.inst`.; 3. Propagates prediction metadata (`no_predict_fastforward` on server; `server_states` / `forward_server_states` on client).; 4. Resets `timeout = nil`, `timeinstate = 0`, `timelineindex = 1`, sets `currentstate = state`, and runs `state.onenter(inst, params)`.; 5. Pushes `"newstate"` on `inst` and moves `self` into `SGManager.updaters`. |
| **`UpdateState(dt)`** (`lines 661-705`) | 1. Increments `timeinstate = timeinstate + dt`.; 2. **Timeout first**: decrements `timeout`; if `< 0.0001`, clears `timeout` and fires `ontimeout(inst)` (returns immediately if state changed).; 3. **Timeline loop**: fires all `timeline[idx]` events with `time <= timeinstate`. If a keyframe transitions states, recursively calls `self:Update(extra_time)` so sub-frame leftover time applies to the new state!; 4. **Continuous hook**: runs `currentstate.onupdate(inst, dt)`. |
| **State-Stamped Buffered Events** (`lines 264-272, 463-494`) | `inst:PushEvent(ev, data)` stamps `data.state = self.currentstate.name` and queues into `bufferedevents`. When `HandleEvents()` drains at tick end: **state-local** `currentstate.events[ev]` runs **only if `data.state == nil or data.state == currentstate.name`** (preventing a stale `animover` queued in State A from firing in State B!). If unhandled or returning `false`/`nil`, falls back to graph-global `sg.events[ev]` (unfiltered by `data.state`). `PushEventImmediate` bypasses the queue (`data.state = nil`). |

## Key State Tags (`SGTagsToEntTags` & Internal Flags)

`SGTagsToEntTags` automatically mirrors 20 SG tags onto C++ entity tags (`attack`, `autopredict`, `busy`, `dirt`,
`doing`, `fishing`, `flight`, `hiding`, `idle`, `invisible`, `lure`, `moving`, `nibble`, `noattack`, `nopredict`,
`pausepredict`, `sleeping`, `working`, `boathopping`, `shouldautopausecontrollerinventory`).

| Tag(s) | Mirrored? | Gameplay & Engine Effect |
| --- | :---: | --- |
| `busy` | Yes | Blocks locomotion, `FacePoint`, `Combat:CanAttack`, and `OnAttacked` hit-stun (often stripped mid-timeline via `FrameEvent` to open early cancel windows). |
| `idle` | Yes | Resting interruptible state; permits `OnLocomote` walk/run start and re-pushing identical `BufferedAction`s. |
| `moving` / `running` / `canrotate` | `moving`: Yes | `moving`/`running` drive `LocoMotor` <-> `OnLocomote` transitions; SG-only `canrotate` gates `Transform` heading updates. |
| `attack` / `abouttoattack` | `attack`: Yes | `Combat:TryAttack` deduplicates `"doattack"` while `attack` is set; `onexit` uses `abouttoattack` to call `combat:CancelAttack()` on interruption. |
| `doing` / `working` | Yes | Active `BufferedAction` vs tool-work execution (`chop`, `mine`, `hammer`, `dig`). |
| `nopredict` / `pausepredict` / `autopredict` | Yes | Client lag-compensation directives (abort prediction, pause locomotion for N frames, or predict full animation locally). |
| `caninterrupt` / `nointerrupt` | No | `caninterrupt` allows hit-stun during `busy`; `nointerrupt` blocks `electrocute` and `knockback`. |
| `noattack` / `flight` / `invisible` | Yes | Excludes entity from `Combat:CanTarget` and AoE `CANT_TAGS`. |

## `CommonHandlers` And `CommonStates` (`scripts/stategraphs/commonstates.lua`)

`commonstates.lua` prevents boilerplate across 250+ creature SGs via stun-throttled `CommonHandlers` and 26
`CommonStates.Add*` state injectors:

| `CommonHandlers` / `CommonStates` Family | Mechanics & Injected States |
| --- | --- |
| **Stun-Lock Protection** (`HitRecoveryDelay`, `ElectrocuteRecoveryDelay`, `OnAttacked`, `OnElectrocute`) | Tracks `_last_hitreact_time` / `_hitreact_count` and randomized `_last_electrocute_time` (+ escalating `_electrocute_resist` on `"epic"` bosses) so rapid multi-hit attacks cannot permanently stun-lock mobs. |
| **Locomotion & Hopping** (`AddIdle`, `AddWalkStates`, `AddRunStates`, `AddHopStates`, `AddAmphibiousCreatureHopStates`, `AddRowStates`) | Injects `idle`, `walk_start`/`walk`/`walk_stop`, `run_start`/`run`/`run_stop`, boat-hopping `hop_pre`/`loop`/`pst`/`cancelhop`, land<->ocean amphibious hops, and shared server/client 45-deg sector boat `row` states. |
| **Combat & Crowd Control** (`AddCombatStates`, `AddFrozenStates`, `AddElectrocuteStates`, `AddSleepExStates`, `AddFossilizedStates`, `AddKnockbackStates`) | Injects `hit`/`attack`/`death`, `frozen`/`thaw`, `electrocute`/`_pst` (ignites `burnable` if flagged), hardened `sleep`/`sleeping`/`wake` (respecting `nosleep`/`nowake` tags), `fossilized`, and decelerating physics `knockback`/`knockbacklanded`. |
| **Hazards, Corpses & Rift Mutations** (`AddSinkAndWashAshoreStates`, `AddVoidFallStates`, `AddCorpseStates`, `AddLunar*MutationStates`, `AddParasiteReviveState`, `AddPossessChassisState`, `AddStalkerCorruptionStates`) | Stops brain during ocean `sink`/`washed_ashore` and cave `abyss_fall`/`abyss_drop`; manages persistent mob `corpse` states and rift transformations (corpse -> lunar mutant, shadow parasite revive, gestalt -> robot chassis, Fuelweaver shadow corruption). |

# Brains, Behaviour Trees, and the `update.lua` AI Loop

While a `StateGraph` controls immediate frame-accurate animation and action execution, a **`Brain`**
(`scripts/brain.lua`) evaluates a **`BT` (Behaviour Tree)** (`scripts/behaviourtree.lua`) to choose longer-horizon
intent (pursuit, kiting, fleeing, foraging, shield timing, tether return).

## `BrainManager` Lifecycle: Sleep Destruction Vs Reference-Counted Stop

`BrainWrangler` (`BrainManager`) schedules awake brains across `updaters`, `tickwaiters[tick]`, and `hibernaters`
(snapshotting `updaters` into `_safe_updaters` each tick so mid-visit `ForceUpdate` or `StopBrain` mutations cannot
corrupt iteration). DST uses **two distinct mechanisms** to suspend a creature's brain:

| Suspension Mode | Trigger | Effect on `inst.brain` | Resume Behavior |
| --- | --- | --- | --- |
| **Memory-Reclaiming Destruction** (`_DisableBrain_Internal`) | `OnEntitySleep` (culling), `RemoveFromScene` (inventory/limbo), or spawned asleep | Calls `brain:_Stop_Internal()`, **destroys `self.brain = nil`** (`_braindisabled = true`), keeps `self.brainfn` class ref | `OnEntityWake` / `ReturnToScene` allocates a **brand-new `self.brain = self.brainfn()`** and runs `OnStart()` + `OnInitializationComplete()` |
| **Reason-Counted Gameplay Pause** (`StopBrain(reason)`) | Temporary hazards (`"sinking"`, `"washed_ashore"`, `"abyss_fall"` in `commonstates.lua`) | Records `_brainstopped[reason] = true` and stops BT **without** nil-ing `self.brain` | `RestartBrain(reason)` clears `reason` and restarts only when `next(_brainstopped) == nil` |

## `BT:Update()` Three-Phase Pass and Sleep Aggregation (`scripts/behaviourtree.lua`)

Every node tracks `status` across four values (`READY`, `RUNNING`, `SUCCESS`, `FAILED`). Each `BT:Update()` runs:

1. **`root:Visit()`**: Top-down evaluation issuing side effects (`locomotor:GoToPoint`, `combat:TryAttack`,
   `locomotor:PushAction(BufferedAction)`, `PushEvent`).
2. **`root:SaveStatus()`**: Copies `lastresult = status` across all nodes for debug inspection (`GetTreeString()`).
3. **`root:Step()`**: Resets any branch where `status ~= RUNNING` back to `READY` (preserving `idx` memory on
   `RUNNING` composites).
4. **Minimum Sleep Aggregation (`BT:GetSleepTime()`)**: Computes `min` over all active `RUNNING` leaf action nodes
   (`nextupdatetime - GetTime()`, `ConditionNode` excluded) **and** active `PriorityNode` re-evaluation timers
   (`lasttime + period - GetTime()`), ensuring higher-priority branches preempt sleeping leaves on schedule.

## Complete `behaviourtree.lua` Node Reference (22 Node Classes & Factories)

*(For all 29 domain leaf/decorator nodes in `scripts/behaviours/*.lua`, see
[Support Packages](../modules/support-packages.md#ai-behaviour-nodes).)*

| Category | Node / Factory | Semantics & Preemption Rules |
| --- | --- | --- |
| **Root / Priority** | `PriorityNode(children, period, noscatter)` | Re-evaluates from child `1` every `period` (default `1s`, initial phase scattered `[0.5p, 1.5p]`), resetting preempted lower children. Running `EventNode`s are only preempted by earlier children or equal/higher-priority `EventNode`s. |
| **Composites** | `SequenceNode(children)` | Stateful AND (`self.idx`): advances on `SUCCESS`, yields/stops on `RUNNING` or `FAILED`. |
| **Composites** | `SelectorNode(children)` | Stateful OR (`self.idx`): advances on `FAILED`, yields/stops on `RUNNING` or `SUCCESS`. |
| **Composites** | `ParallelNode(children)` / `ParallelNodeAny` | Visits all non-`SUCCESS` children (resetting `ConditionNode`s every tick!); fails immediately if any child fails; `ParallelNodeAny` succeeds when first child succeeds. |
| **Composites** | `LoopNode(children, maxreps)` | Repeats `children` sequentially up to `maxreps` passes (infinite if `nil`). |
| **Composites** | `RandomNode(children)` | Picks random starting child when `READY` (wrapping around on `FAILED`); sticks with chosen child while `RUNNING`. |
| **Condition Factories** | `WhileNode(cond, name, node)` | `ParallelNode{ ConditionNode(cond), node }` -- aborts `node` mid-run the instant `cond()` turns false. |
| **Condition Factories** | `IfNode(cond, name, node)` | `SequenceNode{ ConditionNode(cond), node }` -- checks `cond()` once on entry, then runs `node` to completion. |
| **Condition Factories** | `IfThenDoWhileNode(if_c, while_c, name, node)` | `ParallelNode{ MultiConditionNode(if_c, while_c), node }` -- hysteresis entry (`if_c`) vs continuation (`while_c`). |
| **Event & Cooldown** | `EventNode(inst, event, child, prio)` | Subscribes `ListenForEvent(event)`; when fired, sets `triggered = true`, clears `lasttime` on all ancestor `PriorityNode`s, and calls `brain:ForceUpdate()` for immediate next-tick preemption! |
| **Event & Cooldown** | `LatchNode(inst, duration, child)` | Cooldown decorator returning `FAILED` on `READY` visits until `duration` seconds after previous entry. |
| **Decorators** | `NotDecorator` / `FailIfRunningDecorator` / `FailIfSuccessDecorator` | Status remappers (`FailIfSuccessDecorator` wraps `Leash` inside `PriorityNode` so being inside home radius returns `FAILED` and falls through to normal AI). |
| **Leaves** | `ConditionNode` / `MultiConditionNode` / `ConditionWaitNode` / `ActionNode` / `WaitNode` | `ConditionWaitNode` returns `RUNNING` until `fn()` passes; `ActionNode` runs `fn()` and returns `SUCCESS`; `WaitNode(t)` holds `RUNNING` for `t` seconds. |

## Closing the Loop: Why `SGManager` Ticks Before `BrainManager` in `update.lua`

```mermaid
flowchart LR
    S3["Stage 3: UpdatingEnts\nLocoMotor:OnUpdate\nCombat:OnUpdate"]
    S4A["Stage 4A: SGManager:Update(i)\nTimeouts, Timeline & UpdateEvents (animover -> idle)"]
    S3 --> S4A
    S4B["Stage 4B: BrainManager:Update(i)\nSees fresh idle state & DoAction status on SAME tick!"]
    S4A --> S4B
    S4B -->|"DoAction / GoToPoint\nTryAttack / PushEvent"| S3
```

Because `SGManager:Update(i)` completes timeline actions and drains `"animover"` transitions **before**
`BrainManager:Update(i)` runs on tick `i` (`scripts/update.lua:286-294`), `inst.sg:HasStateTag("busy")` and
`DoAction.pendingstatus` are already updated when the Brain visits its Behaviour Tree -- eliminating 1-tick idle
stalls between chained AI actions.

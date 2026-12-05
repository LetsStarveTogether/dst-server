# AI, Behaviour Trees, and StateGraphs

This directory documents **Layer 1C** of the DST Lua architecture: the separation between **longer-horizon AI
decision-making** (`Brain` + `BehaviourTree`) and **frame-accurate action/animation presentation** (`StateGraph` +
`SGwilson_client` lag compensation).

*(For the complete classification of all 264 `scripts/stategraphs/*.lua`, 199 `scripts/brains/*.lua`, and 29
`scripts/behaviours/*.lua` files, see [AI and StateGraph Module Map](../modules/ai-catalog.md) and
[Support Packages](../modules/support-packages.md#ai-behaviour-nodes).)*

## Subsystem Pages

| Guide | Core Questions Answered | Primary Source Files |
| --- | --- | --- |
| [StateGraph Runtime and `CommonStates`](stategraphs.md) | How does `SGManager` achieve 0 CPU cost for idle entities? How do `GoToState`, sub-frame recursive `timeline` execution, state-stamped buffered events, 20 replicated SG tags, and stun-lock protection in `commonstates.lua` work? | `stategraph.lua`, `stategraphs/commonstates.lua`, `entityscript.lua` |
| [Player StateGraphs and Client Lag Compensation](client-prediction-sg.md) | How do `SGwilson` and `SGwilson_client` synchronize over `player_classified.currentstate`? How does Archetype A (`server_states` + `*_lag` + `FlattenMovementPrediction`) differ from Archetype B (`autopredict`)? | `stategraphs/SGwilson.lua`, `stategraphs/SGwilson_client.lua`, `prefabs/player_common.lua` |
| [Brains, Behaviour Trees, and the `update.lua` AI Loop](brains-and-bt.md) | Why are Brains destroyed to `nil` during entity sleep/limbo? How do `BT:Update`, `PriorityNode`, `EventNode`, and min-sleep aggregation work? Why does `SGManager` tick before `BrainManager`? | `brain.lua`, `behaviourtree.lua`, `behaviours/*.lua`, `brains/braincommon.lua`, `update.lua` |

## Decision-to-Presentation Closed Loop

```mermaid
flowchart TD
    Brain["Brain (BrainManager)\nPriorityNode + EventNode"] --> Leaf{"Active Behaviour Leaf"}
    Leaf -->|"DoAction (BufferedAction)"| LocoAct["LocoMotor:PushAction"]
    Leaf -->|"Wander / Follow / RunAway"| LocoMove["LocoMotor:GoToPoint / RunInDirection\npushes 'locomote' event"]
    Leaf -->|"ChaseAndAttack / StandAndAttack"| CombatTry["Combat:TryAttack\npushes 'doattack' event"]
    Leaf -->|"UseShield"| ShieldEv["PushEvent('entershield' / 'exitshield')"]

    LocoAct -->|"On arrival"| StartAct["EntityScript:PushBufferedAction\n-> sg:StartAction(ba)"]
    LocoMove & CombatTry & ShieldEv --> BufEv["sg.bufferedevents\n(stamped with data.state)"]

    StartAct & BufEv --> SG["StateGraphInstance (SGManager)\nonenter -> timeline / timeout -> onexit"]
    Mutate["Authoritative Component Mutation\n(Health / Workable / Inventory)"]
    SG -->|"PerformBufferedAction()\nor combat:DoAttack()"| Mutate
```

## Quick Verification Commands (`dst-scripts/`)

```sh
# Inspect SGManager 4-bucket scheduling, state-stamped events, and SGTagsToEntTags
rg -n "StateGraphWrangler|SGTagsToEntTags|function StateGraphInstance:(GoToState|UpdateState|StartAction)" \
  scripts/stategraph.lua

# Inspect BrainManager sleep buckets and all BehaviourNode classes
rg -n "BrainWrangler|function Brain:|Class\(BehaviourNode|function (WhileNode|IfNode)" \
  scripts/brain.lua scripts/behaviourtree.lua
```

# Entities, Components, Replication, and Actions

This directory documents **Layer 1B** of the DST Lua architecture: how `EntityScript` wraps C++ entities,
orchestrates authoritative components and `SourceModifierList` modifiers, projects state to clients across three
replication tiers, and routes player or AI intent through the action pipeline.

*(For exhaustive component and prefab taxonomies across all 2,459 files in `scripts/components/` and
`scripts/prefabs/`, see [Components Module Map](../modules/components.md) and
[Prefabs Module Map](../modules/prefabs.md).)*

## Subsystem Pages

| Guide | Core Questions Answered | Primary Source Files |
| --- | --- | --- |
| [Entity Model and Component Lifecycle](entity-and-components.md) | What lives on `EntityScript`? How do C++ tags, symmetric event tables, limbo vs sleep, `AddComponent` hook order, update tiers, and `SourceModifierList` work? | `entityscript.lua`, `mainfunctions.lua`, `util/sourcemodifierlist.lua`, `componentutil.lua` |
| [Replication, Classified Prefabs, and Optimistic UI Proxies](replication-and-classifieds.md) | Why do prefabs return early after `SetPristine()` on clients? How do `_cmp`/`__cmp` tags, 19 `*_replica` modules, 15 `SetClassifiedTarget` `*_classified` prefabs, and `EntityScriptProxy` coordinate? | `entityreplica.lua`, `entityscriptproxy.lua`, `components/*_replica.lua`, `prefabs/*_classified.lua` |
| [Action Discovery and Execution Topologies](action-pipeline.md) | How do clients discover valid actions without `inst.components`? How do Master Sim, Predicting Clients (`preview_cb`), and Non-Predicting Clients (`non_preview_cb`) differ? | `actions.lua`, `componentactions.lua`, `bufferedaction.lua`, `components/playeractionpicker.lua`, `components/playercontroller.lua`, `components/locomotor.lua` |

## End-to-End Entity & Action Architecture

```mermaid
flowchart TD
    Spawn["SpawnPrefab -> CreateEntity\nPristine C++ Proxies & Tags\ninst.entity:SetPristine()"]
    Split{"ismastersim?"}
    Spawn --> Split
    AddCmp["AddComponent(name)\n1. Replicate ('_'..name)  2. cmp(inst)\n3. RegisterComponentActions (byte ID)"]
    Split -->|Yes: Server| AddCmp
    Split -->|No: Client| RepEnt["ReplicateEntity(guid)\nBind *_replica + attach *_classified"]

    AddCmp & RepEnt --> Pick["PlayerActionPicker + CollectActions\n(reads ONLY tags, replicas, classifieds)"]
    Pick --> BA["BufferedAction (DynamicPosition)"]
    BA --> Route{"Execution Topology"}
    ServerSG["LocoMotor:PushAction\n-> SGwilson / Creature SG\n-> PerformBufferedAction -> Action.fn"]
    Route -->|"Master / AI"| ServerSG
    PredSG["LocoMotor:PreviewAction -> SGwilson_client\n-> PerformPreview (RPC) -> Server 1-tick FastForward"]
    Route -->|"Client (Predict ON)"| PredSG
    Route -->|"Client (Predict OFF)"| DirectRPC["Immediate RPC on click (noforce=true)\n-> Server pathfinds & executes"]
```

## Quick Verification Commands (`dst-scripts/`)

```sh
# Inspect EntityScript constructor, AddComponent order, and tag-gated replica validation
rg -n "EntityScript = Class|function EntityScript:(AddComponent|RemoveComponent|PushEvent_Internal)" \
  scripts/entityscript.lua
rg -n "REPLICATABLE_COMPONENTS|ValidateReplicaComponent|ReplicateComponent" scripts/entityreplica.lua

# Trace action byte-ID remapping and client/server click dispatch
rg -n "RemapComponentActions|function EntityScript:CollectActions" scripts/componentactions.lua
rg -n "function PlayerController:(OnLeftClick|OnRemoteLeftClick|DoAction|RemoteBufferedAction)" \
  scripts/components/playercontroller.lua
```

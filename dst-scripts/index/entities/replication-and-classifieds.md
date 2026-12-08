# Replication, Classified Prefabs, and Optimistic UI Proxies

Because authoritative components (`inst.components.*`) exist only on the Master Simulation
(`TheWorld.ismastersim == true`), DST projects state to clients across **three distinct network visibility tiers**
while using `EntityScriptProxy` for zero-latency inventory stack previews.

![3-Tier Server-to-Client Replication and Prediction Topology](../assets/network-sync-topology.svg)

## The Pristine Prefab Split Contract

Every networked prefab constructor (`scripts/prefabs/*.lua`) splits execution around `inst.entity:SetPristine()`:

1. **Common Pristine Phase (Server + Client)**: Calls `CreateEntity()`, attaches native C++ proxies (`AddTransform`,
   `AddAnimState`, `AddPhysics`, `AddNetwork`), sets initial bank/build/anim and static tags, and declares any
   entity-hosted netvars in deterministic order.
2. **`inst.entity:SetPristine()`**: Seals the baseline state in C++ so unmodified properties consume zero
   spawn-replication bits.
3. **Client Exit (`if not TheWorld.ismastersim then return inst end`)**: Clients stop here; C++ subsequently invokes
   `ReplicateEntity(guid)` (`scripts/entityreplica.lua:75`) once initial tags arrive.
4. **Master Phase (`ismastersim` only)**: Attaches authoritative `AddComponent(...)` modules, `SetStateGraph`,
   `SetBrain`, and `OnSave` /`OnLoad`.

## Three-Tier Server -> Client State Sync Matrix

| Tier | Carrier | Visibility Scope | Mechanism & Representative Data |
| --- | --- | --- | --- |
| **1. Public Entity State** | `inst.entity` tags, `inst.actionreplica`, `inst.replica.<cmp>` (`19` modules) | All clients within network relevancy radius (`64` units) | C++ tags (`"isdead"`, `"INLIMBO"`, `"CHOP_workable"`, `"_"..cmp`), action collector byte arrays (`actioncomponents`), and public netvars on `inst.GUID` (`combat._target`, `stackable._stacksize`, `inventoryitem._iswet`, `sanity._issane`). |
| **2. Target-Scoped Private State** | Child `*_classified` prefabs (`15` modules, e.g., `player_classified`, `inventory_classified`, `container_classified`) | Restricted by `inst.Network:SetClassifiedTarget(target)`:; - `player`: **only** that player; - `nil`: all nearby clients (multi-opener chest); - `self`/non-player: **nobody** (idle/closed) | ~110+ private player HUD/builder/prediction netvars (`player_classified`), inventory/container slot arrays, item durability/spoilage/recharge percents (`inventoryitem_classified`), WX-78 circuits (`wx78_classified`), Woby courier commands, and private sentient-weapon voices (`lucy_classified`, `wagpunkhat_classified`). |
| **3. Global World & Cluster State** | `TheWorld.net` (`*_network.lua`) & `TheWorld.shard` (`shard_network.lua`) | All connected clients (`SetCanSleep(false)`) / All cluster shards | Replicates `clock`, `seasons`, `weather`/`caveweather`, `worldtemperature`, `nightmareclock`, `quaker`, `worldvoter`, and `worldreset`; dirty events update `TheWorld.components.worldstate` and fire `WatchWorldState` listeners. |

*(Complete 19-row replica, 15-row classified, and 6-row network prefab inventories live in
[Components Module Map](../modules/components.md#complete-network-replica-directory-all-19-_replicalua-modules) and
[Prefabs Module Map](../modules/prefabs.md#complete-target-scoped-classified-prefabs-all-15-_classifiedlua-files).)*

## Tag-Gated Replica Validation & Dynamic Component Lifecycle

```mermaid
stateDiagram-v2
    [*] --> Unreplicated: CreateEntity() + AddNetwork()
    Unreplicated --> ActiveReplica: Server AddComponent('foo')\nAdds tag '_foo' + constructs replica._['foo']
    ActiveReplica --> ClientBound: Client ReplicateEntity(guid)\nConstructs replica._['foo'] & OnEntityReplicated
    ActiveReplica --> DormantReplica: Server RemoveComponent('foo')\nRemoves '_foo', adds '__foo' (keeps netvars alive!)
    DormantReplica --> ActiveReplica: Server re-adds 'foo'\nSwaps '__foo' -> '_foo' (reuses replica._['foo'])
```

- **Why `inst.replica.foo` checks `HasTag("_foo")`**: NetVars bound to `inst.GUID` cannot be destroyed or reordered
  mid-life without corrupting C++ bitstream layout. `UnreplicateComponent` therefore swaps tag `"_foo"` -> `"__foo"`
  : spawning clients still see `"__foo"` and allocate the matching netvars inside `self.replica._["foo"]`, while
  `replica_mt.__index` (`ValidateReplicaComponent`) returns `nil` whenever `"_foo"` is absent!
- **`PrereplicateComponent(name)`**: Used during prefab init when a replicable component might be added **after**
  spawn, pre-allocating its netvar layout under `"__foo"` before `SetPristine()`.

## Optimistic Client Previews via `EntityScriptProxy` (`scripts/entityscriptproxy.lua`)

When a client splits half a stack in an inventory or chest (`inventory_classified.lua`, `container_classified.lua`),
only **one** underlying item `EntityScript` exists on the client during the round-trip to the server:

1. The UI wraps the same item in two `EntityScriptProxy(item)` instances with distinct
   `SetProxyProperty("stackable_preview_context", ctx)` tags (one for the source slot, one for `"activeitem"` on the
   cursor).
2. `EntityScriptProxy` wraps `.replica` so `proxy.replica.stackable.inst` resolves back to the **proxy** rather than
   the raw item, allowing `stackable_replica:StackSize()` to return two different optimistic counts simultaneously
   until the server confirms or a 2-second `TIMEOUT` reverts the preview.

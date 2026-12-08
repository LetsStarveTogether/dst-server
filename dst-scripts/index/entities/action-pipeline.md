# Action Discovery and Execution Topologies

DST models every interactive verb -- chopping, attacking, eating, deploying, rowing, spellcasting -- through **308
`Action` definitions** (`scripts/actions.lua`), **221 byte-indexed component collectors**
(`scripts/componentactions.lua`), and a **`BufferedAction` envelope** (`scripts/bufferedaction.lua`) that executes
across **three distinct network topologies**.

## `Action` Schema and `COMPONENT_ACTIONS` Byte-ID Discovery

Because clients lack `inst.components.*`, `RemapComponentActions()` assigns all **221** action-bearing component
names a deterministic byte ID (`1..221`), replicated on `inst.actionreplica.actioncomponents` (`net_bytearray`).
`EntityScript:CollectActions(scene, ...)` iterates those byte IDs and runs collector functions that inspect **only
tags, replicas, and `player_classified`**.

| `COMPONENT_ACTIONS` Table | Collectors | Signature | Trigger Context in `PlayerActionPicker` |
| --- | ---: | --- | --- |
| `SCENE` | 92 | `(inst, doer, actions, right)` | Direct click/button on world entity `inst` (plus `inherentsceneaction`, fallback `WALKTO`). |
| `USEITEM` | 87 | `(inst, doer, target, actions, right)` | Active cursor item `inst` used on world entity `target`. |
| `POINT` | 17 | `(inst, doer, pos, actions, right, target)` | Active/equipped/spellbook item `inst` aimed at ground/ocean `pos` (`deployable`, `aoetargeting`, `blinkstaff`). |
| `EQUIPPED` | 33 | `(inst, doer, target, actions, right)` | `EQUIPSLOTS.HANDS` item `inst` used on world entity `target` (`tool`, `weapon`, `lighter`). |
| `INVENTORY` | 56 | `(inst, doer, actions, right)` | Item `inst` clicked inside an inventory/container slot (`edible`, `equippable`, `healer`, `reader`). |
| `ISVALID` | 3 | `(inst, action, right) -> bool` | Work/action tag validator (`workable`, `pickable`, `lunarhailbuildup`) queried by `inst:IsActionValid`. |

| Key `Action` Fields (`actions.lua`) | Pipeline Role |
| --- | --- |
| `priority` | Sort key in `PlayerActionPicker:SortActionList` (`10` = `BLINK`/`CASTAOE`, `3` = `HAMMER`, `2` = `ATTACK`, `1` = `PICKUP`, `-3` = `LOOKAT`, `-4` = `WALKTO`). |
| `instant` / `do_not_locomote` | `instant` skips both `LocoMotor` and SG states (`EQUIP`, `LOOKAT`); `do_not_locomote` skips walking and enters SG in-place (`OCEAN_FISHING_REEL`). |
| `distance` / `arrivedist` / `extra_arrive_dist` / `customarrivecheck` | Governs `LocoMotor` arrival stopping radius (with dynamic shore/boat padding or custom range predicates; `math.huge` acts anywhere). |
| `mount_valid` / `ghost_valid` / `encumbered_valid` / `paused_valid` | Checked against `PlayerActionPicker.actionfilterstack` (mounted `20`, heavy-lifting `10`, floater `15`, ghost `99`, paused `999`). |
| `canforce` & `rangecheckfn` | Under client movement prediction (`noforce == nil`), lets the server walk to the client's predicted `action_pos` and test `rangecheckfn(doer, target)` (default 4u) instead of re-pathfinding from scratch. |
| `fn(bufferedaction)` | Authoritative server side-effect invoked inside `BufferedAction:Do()` (note: `BufferedAction.pos` uses `DynamicPosition` so boat-relative points move with `walkable_platform`). |

## The Three Execution Topologies

```mermaid
sequenceDiagram
    participant In as Input / ActionPicker
    participant CLoco as Client LocoMotor & SGwilson_client
    participant RPC as RPC.LeftClick / PredictWalking
    participant SLoco as Server LocoMotor & SGwilson
    participant Do as BufferedAction:Do -> Action.fn

    Note over In,Do: Topology A: Master Simulation (Host / AI Brain)
    In->>SLoco: DoAction -> LocoMotor:PushAction -> GoToEntity/Point
    SLoco->>SLoco: PushBufferedAction -> sg:StartAction -> GoToState
    SLoco->>Do: Timeline frame -> PerformBufferedAction() -> ba:Do()

    Note over In,Do: Topology B: Client WITH Movement Prediction (Lag Compensation ON)
    In->>CLoco: Attach act.preview_cb -> LocoMotor:PreviewAction (local walk)
    CLoco->>RPC: Stream RPC.PredictWalking each moving tick (rubber-band if > 4u)
    CLoco->>CLoco: Local arrival -> PreviewBufferedAction -> SGwilson_client (*_lag)
    CLoco->>RPC: PerformPreviewBufferedAction flushes final pos & fires act.preview_cb!
    RPC->>SLoco: Re-collect actions with CLIENT_REQUESTED_ACTION; forced=true if canforce
    SLoco->>Do: SGwilson (1-tick FastForward) -> PerformBufferedAction -> isperformactionsuccess

    Note over In,Do: Topology C: Client WITHOUT Movement Prediction (Lag Compensation OFF)
    In->>RPC: Attach & fire act.non_preview_cb IMMEDIATELY on click (noforce=true)
    RPC->>SLoco: Server pathfinds, walks, hops platforms, enters SGwilson
    SLoco->>Do: PerformBufferedAction -> replicates Transform / AnimState / Tags to client
```

| Dimension | Topology A: Master Sim | Topology B: Predicting Client | Topology C: Non-Predicting Client |
| --- | --- | --- | --- |
| Client `locomotor` & `sg` | Authoritative `locomotor` + `SGwilson` | Local `locomotor` + `embarker` + `SGwilson_client` | `locomotor = nil`, `embarker = nil`, `sg = nil` |
| When Action RPC Sends | N/A (local) | **Deferred until local arrival** (`PerformPreviewBufferedAction` -> `preview_cb`) | **Immediately on click** (`DoAction` -> `non_preview_cb`) |
| `noforce` Wire Flag | N/A | `nil` (enables `act.forced = true` if `action.canforce`) | `action.canforce` (truthy -> forces server to pathfind) |
| Boat / Platform Hopping | Server `embarker` | Client initiates via `RPC.StartHop` | Server initiates automatically |
| Latency Hiding / Abort | Direct execution | Server fast-forwards SG 1 tick; `pausepredictionframes` / `nopredict` aborts client preview | Pure server-streamed transforms & animations |

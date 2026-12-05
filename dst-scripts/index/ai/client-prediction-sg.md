# Player StateGraphs and Client Lag Compensation

Players never run a `Brain`; instead, `PlayerController` drives **`SGwilson.lua`** (~29,000 lines,
server-authoritative) and, when client movement prediction ("Lag Compensation") is enabled on a remote client,
**`SGwilson_client.lua`** (~8,875 lines, replica-only preview FSM; ghosts pair `SGwilsonghost` with
`SGwilsonghost_client`).

## Server Vs Client Player StateGraph Comparison

| Aspect | Server `SGwilson.lua` | Client `SGwilson_client.lua` |
| --- | --- | --- |
| State Reads | Authoritative `inst.components.*` (`inventory`, `combat`, `rider`, `health`) | Replicas & netvars only (`inst.replica.*`, `inst.player_classified`, C++ tags) |
| Action Execution | `inst:PerformBufferedAction()` -> `BufferedAction:Do()` -> `Action.fn` | `inst:PerformPreviewBufferedAction()` -> flushes walk pos + sends action RPC |
| State Broadcast | `OnNewState` writes `player_classified.currentstate` (`set_local(0)` then `set(name)`) | Polls `inst.sg:ServerStateMatches()` against `self.server_states` hash set |
| Latency Offset | `StartAction` fast-forwards `AnimState` + `sg:FastForward(1/30)` by 1 tick (unless `no_predict_fastforward`) | Holds `*_lag` loop up to `TIMEOUT = 2s` or predicts locally (`autopredict`) |

*(Why `set_local(0)` before `set(name)` on `currentstate`? Because re-entering the **same** state twice in a row --
e.g., repeated `chop` or `doshortaction` swings -- would otherwise leave `net_hash` unchanged and fail to fire a
dirty update to the waiting client!)*

## The Two Client Prediction State Archetypes

```mermaid
sequenceDiagram
    participant CSG as Client SGwilson_client
    participant Net as RPC & player_classified
    participant SSG as Server SGwilson

    Note over CSG,SSG: Archetype A: Lag-Handshake Preview (server_states = {...})
    CSG->>CSG: Enter chop_start: play chop_pre -> push chop_lag loop; SetTimeout(2s)
    CSG->>Net: PerformPreviewBufferedAction() -> RPC.LeftClick(CHOP)
    Net->>SSG: GoToState('chop_start') -> GoToState('chop') [FastForward 1 tick]
    SSG->>Net: currentstate:set_local(0) -> set('chop')
    Net-->>CSG: onupdate sees ServerStateMatches() & FlattenMovementPrediction()
    CSG->>CSG: GoToState('idle', 'noanim') [stops client prediction; server AnimState takes over seamlessly!]

    Note over CSG,SSG: Archetype B: Full Local Prediction (autopredict, no server_states)
    CSG->>CSG: Enter attack / run / hop_pre: checks replica.combat:InCooldown()
    CSG->>Net: PerformPreviewBufferedAction() -> RPC.LeftClick(ATTACK)
    CSG->>CSG: Plays full swing locally -> replica.combat:StartAttack() -> exits to idle on animqueueover
    SSG->>SSG: Enters 'attack' (tagged 'autopredict' so C++ does NOT snap client AnimState)
```

| Mechanism | Source Anchor | Exact Runtime Behavior |
| --- | --- | --- |
| **`forward_server_states = true`** | `stategraph.lua:572`, `SGwilson_client.lua:7175` | Thin wrapper client states (e.g., `pumpkincarving_pre`, `openslingshotmods`, `start_pocket_rummage`) declare `server_states = {...}, forward_server_states = true` and immediately `GoToState("longaction_busy")` in `onenter`, forwarding their target server state hashes into the shared `longaction_busy` wait state. |
| **Fallback `previewaction`** | `SGwilson_client.lua:2176`, `stategraph.lua:420` | If a non-instant action lacks a dedicated `ActionHandler` in `SGwilson_client`, `PreviewAction` enters `"previewaction"` (plays `idle_loop`, sends RPC, waits up to 2s or until `bufferedaction == nil`). |
| **Early Local Cancel** | `SGwilson_client.lua:3208, 7209` | Timeline keyframes strip `"busy"` after 4-7 frames in `dolongaction` / `longaction_busy` so movement input clears `inst.bufferedaction`; `onupdate` detects `bufferedaction == nil`, plays `*_pst`, and returns to `"idle"`. |
| **2-Second Timeout Fallback** | `SGwilson_client.lua:7` (`TIMEOUT = 2`) | If packet loss or server validation rejects an RPC, `ontimeout` calls `inst:ClearBufferedAction()`, plays `*_pst`, and resets to `"idle"`. |
| **Server Prediction Abort (`nopredict` / `pausepredict`)** | `player_common.lua:870`, `playercontroller.lua:764` | Entering a server `"nopredict"` state (`sink`, `abyss_fall`, `washed_ashore`, `death`) or calling `RemotePausePrediction(frames)` (`hit`, `dissipate` -> `pausepredictionframes`) triggers C++ `"cancelmovementprediction"` on the client -> `GoToState("idle", "cancel")`, halting `locomotor` without overwriting the server's replicated animation. |

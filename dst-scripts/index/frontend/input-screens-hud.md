# Input Precedence, Screen Stack, HUD, and Crafting UI

DST routes hardware input from C++ callbacks into **`TheInput`** (`scripts/input.lua`), gives **`TheFrontEnd`**
(`scripts/frontend.lua`) first refusal across its **`Screen` / `Widget` focus tree**, and falls through to gameplay
(`PlayerController`) **only** when no UI widget consumes the control.

## 1. Input Precedence and `FrontEnd` Screen Stack

```mermaid
flowchart LR
    Cpp["C++ OnControl / OnRawKey /\nOnMouseButton / OnText"]
    In["TheInput (input.lua)\n7 Virtual Control Schemes\nMouse Raycast (World vs HUD)"]
    Cpp --> In
    FE["TheFrontEnd:OnControl (frontend.lua)\nBlocks if mid-fade or global_error_widget\nRemaps CONTROL_PRIMARY -> CONTROL_ACCEPT"]
    In -->|"1. UI First!"| FE
    FE --> Top["screenstack[#screenstack]:OnControl\nTraverses down single focus=true Widget path"]
    Stop["Clears player.sg.statemem.retarget\n(prevents accidental world click/attack)"]
    Top -->|"returns true (Consumed)"| Stop
    Top -->|"returns false"| Play["2. Gameplay Fallback\nInput.oncontrol -> PlayerController"]
```

| Layer | Source (`scripts/...`) | Key Architectural Mechanics |
| --- | --- | --- |
| **Virtual Controls & Raycast** | `input.lua` | `ResolveVirtualControls` multiplexes Right Stick and D-Pad across 7 `CONTROL_SCHEME_CAM_AND_INV` presets (twin-stick aiming vs camera vs inventory nav). `Input:OnUpdate` raycasts `GetEntitiesAtScreenPoint`, distinguishing `GetWorldEntityUnderMouse()` (`Transform ~= nil`) from `GetHUDEntityUnderMouse()` (`Transform == nil`). |
| **`FrontEnd` Roots & Fades** | `frontend.lua` | Maintains `screenroot` (`screenstack[1..N]`, back fades, `consoletext`, `serverpausewidget`) and `overlayroot` (`helptext`, `globalwidgetroot`, top fades, chapter titles) + `gameinterface` entity. Supports 4 fade types (`"black"`, `"white"`, `"swipe"` shader, `"alpha"`). |
| **Pause-Safe `Widget` Tree** | `widgets/widget.lua`, `widgets/screen.lua` | Every `Widget` spawns an entity tagged `"widget"` + `"UI"` with `UITransform` and `uianim`. **`UpdateWhilePaused(true)` is the default**: `Widget` aliases `inst.DoPeriodicTask` to `DoStaticPeriodicTask` so menus keep animating during server pause (gameplay-bound badges use `DoSimPeriodicTask`). Focus forms **one active path** from `Screen` down to `GetDeepestFocus()`. |

## 2. In-Game `PlayerHud` and `Controls` Hierarchy (`screens/playerhud.lua`, `widgets/controls.lua`)

```mermaid
flowchart TD
    HUD["PlayerHud (Screen 'HUD')"]
    Over1["overlayroot: 20+ Full-Screen Overlays\nVignette, Canopy, RainDome, Storms, Visors, Damage, WagpunkUI"]
    HUD --> Over1
    HUD --> Under["under_root: Zoom Clouds, EventAnnouncer,\nOff-Screen Player TargetIndicators"]
    HUD --> Over2["over_root: Storm Dust Shaders, MindControl,\nParasiteThrall, WxPower, ShroudenOver"]
    HUD --> Pop["popupstats_root: World-Projected PopupNumber & RingMeter"]
    HUD --> Root["root -> Controls(owner)"]

    Root --> Left["left_root: CraftingMenuHUD\nPinBar + Filter/Recipe Grid + SkinSelector"]
    Right["topright_root: UIClock + StatusDisplays\nVitals/Boat/Character Badges + WX Circuits + VoteDialog"]
    Root --> Right
    Bot["bottom_root: InventoryBar (10-15 InvSlots,\nEquipSlots, Integrated Backpack, HudCompass)\n+ PlayerDeathNotification"]
    Root --> Bot
    Root --> Cont["5 Container Roots: under / chest / over /\nside_behind / side_inv"]
    Float["HoverText (Mouse) vs 4 FollowText Hints (Controller)\n+ SpellWheel & CommandWheel + ChatQueue (7-row)"]
    Root --> Float
```

## 3. End-to-End Crafting UI -> Server `Builder` Pipeline

```mermaid
sequenceDiagram
    participant Menu as CraftingMenuHUD / Details
    participant Click as widgetutil: DoRecipeClick
    participant Rep as builder_replica & player_classified
    participant Ctrl as PlayerController -> RPC
    participant Srv as Server networkclientrpc -> Builder

    Menu->>Menu: RebuildRecipes() classifies AllRecipes[k]\n(buffered / prototype / has_ingredients / hint / hide)
    Menu->>Click: DoRecipeClick(owner, recipe, skin)
    Click->>Rep: Check not busy, KnowsRecipe / CanPrototype, HasIngredients (or craftable sub-ingredient!)
    alt Non-Placer Item (recipe.placer == nil)
        Click->>Ctrl: builder:MakeRecipeFromMenu -> RemoteMakeRecipeFromMenu
        Ctrl->>Srv: SendRPCToServer(RPC.MakeRecipeFromMenu, recipe.rpc_id, skin_index)
        Srv->>Srv: Re-verify range/skin ownership -> auto-craft sub-ingredients -> SG build -> spawn product
    else Structure / Placer (recipe.placer ~= nil)
        Click->>Rep: BufferBuild(name) -> optimistic preview deduct + RPC.BufferBuild
        Click->>Ctrl: StartBuildPlacementMode(recipe, skin) [spawns local placer ghost]
        Ctrl->>Srv: On confirm click: RPC.MakeRecipeAtPoint(rpc_id, boat_rel_x, z, rot, skin_idx, platform)
        Srv->>Srv: Verify IsBuildBuffered & Map:CanDeployRecipeAtPoint -> clear buffer -> build structure
    end
```

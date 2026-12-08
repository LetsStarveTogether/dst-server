# Frontend UI, Static Data, and Media

This directory documents **Layer 1F** of the DST Lua architecture: how client input, `FrontEnd` screens, pause-safe
`Widget` focus trees, the `PlayerHud`, and Redux crafting menus connect to authoritative server RPCs, alongside
DST's static data registries (`TUNING`, `STRINGS`, `.po` localization, cosmetics, compendium books, FMOD mixing, and
post-process shaders).

*(For the complete 410-file UI breakdown across `scripts/screens/` and `scripts/widgets/`, see
[Screens and Widgets Module Map](../modules/ui-catalog.md).)*

## Subsystem Pages

| Guide | Core Questions Answered | Primary Source Files |
| --- | --- | --- |
| [Input Precedence, Screen Stack, HUD, and Crafting UI](input-screens-hud.md) | Why does UI block world clicks? How do the 7 virtual controller schemes, `FrontEnd` `screenroot`/`overlayroot`, single-path `Widget` focus, pause-safe `DoStaticPeriodicTask`, `PlayerHud` layers, and `DoRecipeClick` -> `Builder` RPCs work? | `input.lua`, `frontend.lua`, `widgets/widget.lua`, `screens/playerhud.lua`, `widgets/controls.lua`, `widgets/widgetutil.lua`, `widgets/redux/craftingmenu_*.lua` |
| [Static Data, Localization, Cosmetics, Compendium, and Media](data-skins-media.md) | How do `AddTuningModifier`, `.po` `TranslateStringTable`, UTF-8 PUA glyphs, `PREFAB_SKINS_IDS` wire indices, 16-bucket Scrapbook bitmasks, 468 declarative FX defs, `TheMixer` 10-bus snapshots, and the 6-stage `PostProcessor` shader chain work? | `constants.lua`, `tuning.lua`, `strings.lua`, `translator.lua`, `prefabskins.lua`, `skinsutils.lua`, `screens/redux/scrapbookdata.lua`, `fx.lua`, `mixer.lua`, `postprocesseffects.lua` |

## Client Presentation Vs Server Authority Boundary

```mermaid
flowchart LR
    Data["Static Registries\nTUNING / STRINGS / AllRecipes\nPREFAB_SKINS / scrapbookdata / fx"]
    UI["Client Presentation\nTheInput -> TheFrontEnd\nScreen -> Widget / PlayerHud\nTheMixer + PostProcessor"]
    Data --> UI
    Rep["Replicated State\ninst.replica.* + *_classified\n+ TheWorld.net"] --> UI
    Srv["Server Validation & Execution\nnetworkclientrpc.lua -> Builder /\nInventory / PlayerController / Voter"]
    UI -->|"Never mutates server world directly!\nSends RPC / SlashCmd / BufferedAction"| Srv
    Srv --> Rep
```

## Quick Verification Commands (`dst-scripts/`)

```sh
# Trace UI-before-gameplay input consumption and crafting click dispatch
rg -n "function Input:OnControl|function FrontEnd:(OnControl|PushScreen|PopScreen)" scripts/input.lua scripts/frontend.lua
rg -n "function DoRecipeClick" scripts/widgets/widgetutil.lua

# Inspect localization in-place mutation, skin RPC indices, and post-process shader ordering
rg -n "function TranslateStringTable" scripts/translator.lua
rg -n "PREFAB_SKINS_IDS" scripts/prefabskins.lua
rg -n "PostProcessor:AddPostProcessEffect" scripts/postprocesseffects.lua
```

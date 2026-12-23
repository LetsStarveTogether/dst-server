# File and Module Maps

Klei build **`768999`** (commit `33d03c1f`, 2026-12-22) contains 4,119 Lua files and 15 other tracked files.
The module maps group these files by role and show which code runs on the server, client or isolated worldgen VM.

## Complete Source Tree Census (Build `768999`)

| Source Path | Tracked Files | Lua Files | Non-Lua | Lua Lines (LF) | Module Map |
| --- | ---: | ---: | ---: | ---: | --- |
| `scripts/prefabs/` | 1,637 | 1,637 | 0 | 472,641 | [Prefabs Module Map](prefabs.md) |
| `scripts/components/` | 836 | 836 | 0 | 162,684 | [Components Module Map](components.md) |
| `scripts/map/**` | 447 | 447 | 0 | 157,708 | [Map and Worldgen Module Map](map-catalog.md) |
| `scripts/widgets/**` | 276 | 276 | 0 | 79,843 | [Screens and Widgets Module Map](ui-catalog.md) |
| `scripts/stategraphs/` | 265 | 265 | 0 | 181,823 | [AI and StateGraph Module Map](ai-catalog.md) |
| `scripts/` *(root)* | 224 | 223 | 1 | 312,792 | [Root Scripts Module Map](root-scripts.md) |
| `scripts/brains/` | 200 | 200 | 0 | 30,122 | [AI and StateGraph Module Map](ai-catalog.md) |
| `scripts/screens/**` | 138 | 138 | 0 | 58,570 | [Screens and Widgets Module Map](ui-catalog.md) |
| `scripts/scenarios/` | 50 | 50 | 0 | 3,083 | [Support Packages Module Map](support-packages.md#set-piece-scenarios) |
| `scripts/behaviours/` | 29 | 29 | 0 | 2,830 | [Support Packages Module Map](support-packages.md#ai-behaviour-nodes) |
| `scripts/languages/` | 15 | 2 | 13 | 205 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| `scripts/util/` | 11 | 11 | 0 | 1,720 | [Support Packages Module Map](support-packages.md#utility-modules) |
| `scripts/nis/` | 2 | 2 | 0 | 101 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| `scripts/tools/` | 2 | 2 | 0 | 496 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| `scripts/cameras/` | 1 | 1 | 0 | 598 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| `scripts/.github/workflows/` | 1 | 0 | 1 | 0 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| **TOTAL** | **4,134** | **4,119** | **15** | **1,465,216** | **Tracked files** |

*(Note: `scripts/nis/xbnyn.lua` is an 18.9 KB precompiled Lua 5.1 bytecode `.lua` file; the 15 non-Lua files are
`scripts/controller.vdf`, `scripts/.github/workflows/update.yml`, `scripts/languages/strings.pot`, and 12
`scripts/languages/*.po` catalogs.)*

```mermaid
flowchart TD
    Root["scripts/ root (224)\nVM Boot, OOP, RPC, Data, Shaders"]
    Util["Support Packages (111)\nutil (11) / behaviours (29) / scenarios (50)\nlanguages (15) / cameras / nis / tools"]
    Comp["components/ (836)\n817 Primary + 19 *_replica"]
    Pref["prefabs/ (1,637)\n2,526 Prefab calls + 218 Placers + 1,868 Skins\n15 *_classified + 6 *_network"]
    AI["stategraphs/ (265) & brains/ (200)\nPresentation FSMs + Decision BTs"]
    Map["map/ (447)\n44 Core + Levels/Tasks/Rooms + 343 Static Layouts"]
    UI["screens/ (138) & widgets/ (276)\nFrontEnd Stack, Redux Menus, PlayerHud"]

    Root --> Comp & Pref & AI & Map & UI
    Util --> Comp & AI & Map & UI
    Comp --> Pref
    AI --> Pref
```

## Agent Search Playbook (`dst-scripts/`)

Use targeted `git` / `rg` queries instead of loading giant raw inventories into context:

```sh
# 1. Verify exact submodule commit, build number, and directory file counts
git -C scripts log -1 --format='%h %as %s'
git -C scripts ls-files | awk -F/ 'NF==1{print "(root)"} NF>1{print $1"/"}' | sort | uniq -c | sort -rn

# 2. Diff changed Lua scripts since the indexed build (33d03c1f / build 768999)
git -C scripts diff --name-status 33d03c1f..HEAD

# 3. Locate where a prefab, component, action, or RPC is defined
rg -n 'Prefab\("dragonfly"' scripts/prefabs
rg -n '^\s*CHOP\s*=\s*Action\(' scripts/actions.lua
rg -n '^\s*MakeRecipeFromMenu\s*=' scripts/networkclientrpc.lua
```

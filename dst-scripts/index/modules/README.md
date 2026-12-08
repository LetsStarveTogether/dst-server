# File and Module Maps

This directory forms **Layer 0** of the DST Scripts Index: a complete, zero-omission decomposition of all **4,113
tracked files** (**4,098 `.lua` modules** totaling ~1.47M lines + **15 non-Lua files**) in `dst-scripts/scripts` at
Klei build **`765779`** (commit `7694d415`, 2026-12-02).

Instead of dumping raw filename lists that duplicate `git ls-files`, every module map classifies files by
architectural role, ownership boundary (server vs client vs isolated worldgen VM), and cross-module contracts.

## Complete Source Tree Census (Build `765779`)

| Source Path | Tracked Files | Lua Files | Non-Lua | ~Lua Lines | Module Map |
| --- | ---: | ---: | ---: | ---: | --- |
| `scripts/prefabs/` | 1,624 | 1,624 | 0 | 468,549 | [Prefabs Module Map](prefabs.md) |
| `scripts/components/` | 835 | 835 | 0 | 162,211 | [Components Module Map](components.md) |
| `scripts/map/**` | 447 | 447 | 0 | 139,852 | [Map and Worldgen Module Map](map-catalog.md) |
| `scripts/widgets/**` | 274 | 274 | 0 | 79,703 | [Screens and Widgets Module Map](ui-catalog.md) |
| `scripts/stategraphs/` | 264 | 264 | 0 | 179,554 | [AI and StateGraph Module Map](ai-catalog.md) |
| `scripts/` *(root)* | 225 | 224 | 1 | 311,154 | [Root Scripts Module Map](root-scripts.md) |
| `scripts/brains/` | 199 | 199 | 0 | 30,089 | [AI and StateGraph Module Map](ai-catalog.md) |
| `scripts/screens/**` | 136 | 136 | 0 | 57,406 | [Screens and Widgets Module Map](ui-catalog.md) |
| `scripts/scenarios/` | 50 | 50 | 0 | 3,127 | [Support Packages Module Map](support-packages.md#set-piece-scenarios) |
| `scripts/behaviours/` | 29 | 29 | 0 | 2,845 | [Support Packages Module Map](support-packages.md#ai-behaviour-nodes) |
| `scripts/languages/` | 15 | 2 | 13 | 207 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| `scripts/util/` | 9 | 9 | 0 | 1,355 | [Support Packages Module Map](support-packages.md#utility-modules) |
| `scripts/nis/` | 2 | 2 | 0 | 103 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| `scripts/tools/` | 2 | 2 | 0 | 498 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| `scripts/cameras/` | 1 | 1 | 0 | 599 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| `scripts/.github/workflows/` | 1 | 0 | 1 | 0 | [Support Packages Module Map](support-packages.md#camera-cinematics-tools-and-languages) |
| **TOTAL** | **4,113** | **4,098** | **15** | **1,437,252** | **100% Tracked Coverage** |

*(Note: `scripts/nis/xbnyn.lua` is an 18.9 KB precompiled Lua 5.1 bytecode `.lua` file; the 15 non-Lua files are
`scripts/controller.vdf`, `scripts/.github/workflows/update.yml`, `scripts/languages/strings.pot`, and 12
`scripts/languages/*.po` catalogs.)*

```mermaid
flowchart TD
    Root["scripts/ root (225)\nVM Boot, OOP, RPC, Data, Shaders"]
    Util["Support Packages (109)\nutil (9) / behaviours (29) / scenarios (50)\nlanguages (15) / cameras / nis / tools"]
    Comp["components/ (835)\n816 Authoritative + 19 *_replica"]
    Pref["prefabs/ (1,624)\n2,509 Prefabs + 216 Placers + 1,846 Skins\n15 *_classified + 6 *_network"]
    AI["stategraphs/ (264) & brains/ (199)\nPresentation FSMs + Decision BTs"]
    Map["map/ (447)\n44 Core + Levels/Tasks/Rooms + 343 Static Layouts"]
    UI["screens/ (136) & widgets/ (274)\nFrontEnd Stack, Redux Menus, PlayerHud"]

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

# 2. Diff changed Lua scripts since the indexed build (7694d415 / build 765779)
git -C scripts diff --name-status 7694d415..HEAD

# 3. Locate where a prefab, component, action, or RPC is defined
rg -n 'Prefab\("dragonfly"' scripts/prefabs
rg -n '^\s*CHOP\s*=\s*Action\(' scripts/actions.lua
rg -n '^\s*MakeRecipeFromMenu\s*=' scripts/networkclientrpc.lua
```

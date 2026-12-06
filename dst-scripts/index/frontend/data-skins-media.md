# Static Data, Localization, Cosmetics, Compendium, and Media

Over **380,000 lines** of root and Redux scripts hold declarative datasets (`TUNING`, `STRINGS`, `PREFAB_SKINS`,
`CLOTHING`, `scrapbookdata`, `fx`) and client presentation pipelines (Gettext `.po` translation, FMOD bus mixing,
and post-processing shaders). None of these tables mutate gameplay on their own; always trace from the registration
key to its authoritative component or widget consumer.

## 1. Constants, Dynamic `TUNING`, and Localization

| Subsystem | Source Files | Architecture & Key Details |
| --- | --- | --- |
| **Engine & Gameplay Enums** | `constants.lua` | Defines `FRAMES = 1/30`, `TILE_SCALE = 4`, culling radii (`ENTITY_POPIN_RADIUS = 64`), `CONTROL_*` / `VIRTUAL_CONTROL_*`, `COLLISION` bitmasks, `DST_CHARACTERLIST`, `SPECIAL_EVENTS`, `USERFLAGS`, `UICOLOURS`. |
| **Dynamic `TUNING` Metatable** | `tuning.lua` | `Tune()` builds ~9,800 balance keys (`SEG_TIME = 30`, `TOTAL_DAY_TIME = 480`, `WILSON_HEALTH = 150`). `AddTuningModifier(var, fn, val)` nils `TUNING[var]` so `__index` computes `fn(val)` on demand. (`tuning_override.lua` is a deprecated no-op stub replaced by `worldsettings_overrides.lua`.) |
| **Gettext `.po` & UTF-8 PUA Glyphs** | `strings.lua`, `translator.lua`, `languages/loc.lua`, `languages/*.po` | `strings.lua` defines 673 English sub-tables (plus `strings_stageactor`, `strings_pretranslated`, `skin_strings`). `LanguageTranslator` parses `POT Version: 2.0` (`msgctxt "STRINGS.PATH"`) across 12 `.po` catalogs and mutates `STRINGS` in-place via `TranslateStringTable(STRINGS)`. Uses UTF-8 Private Use Areas **`U+E000..F8FF`** for controller/UI icons and **`U+F0000..FFFFD`** for chat emojis. |
| **Profanity Filter** | `wordfilter.lua`, `util/profanityfilter.lua` | Combines 209 `smallhash` exact-word uint32 keys with 13 `TheSim:DecodeKleiData`-encoded loose substrings. |

## 2. Skins, Cosmetics, and Wire ID Mapping

```mermaid
flowchart LR
    Export["Auto-Generated Catalogs\nprefabskins / clothing / beefalo\nemotes / emojis / misc / strings"]
    Boot["skins_defs_data.lua\nTheInventory:AddRestrictedBuildFromLua\n+ PREFAB_SKINS_IDS[prefab][skin] = idx"]
    Export --> Boot
    UI["Client Wardrobe / Crafting SkinSelector\nTheInventory:CheckOwnershipGetLatest\nSends integer skin_index over RPC"]
    Boot --> UI
    Srv["Server Validation & Application\nTheInventory:CheckClientOwnership(userid, skin)\nprefabskin.lua *_init_fn / *_clear_fn"]
    UI --> Srv
```

- **17 Rarity Tiers (`skinsutils.lua`)**: Spans `Complimentary` /`Common` through `Elegant`, `HeirloomElegant`, and
  `ProofOfPurchase` (with `Woven` /`Lustrous` modifiers), driving Trade Inn bartering (`trade_recipes.lua`) and
  `BarterQueue` Spool unraveling (`barterqueue.lua`).
- **Collection Filtering (`item_blacklist.lua`)**: `ITEM_DISPLAY_BLACKLIST` hides internal sub-entity skin prefabs
  (`*_builder`, `*_upgraded_*`, waxed plants) from `ItemExplorer` grids.

## 3. Compendium: Scrapbook, Cookbook, and Plant Registry

| Compendium Book | Dataset & Persistence Modules | Storage & Sync Format |
| --- | --- | --- |
| **Scrapbook** | `screens/redux/scrapbookdata.lua`, `scrapbook_prefabs.lua`, `scrapbookpartitions.lua` | **1,915 static entries** across 6 types (`creature`, `giant`, `item`, `food`, `thing`, `POI`) exported by `d_createscrapbookdata()`. `TheScrapbookPartitions` packs 24 character-inspection bits + 8 view flags per entry into **16 32-bit `TheInventory` hash buckets**. |
| **Cookbook** | `cookbookdata.lua` (`TheCookbook`), `components/cookbookupdater.lua` | JSON `"cookbook"` file + pipe-delimited `TheInventory:SetCookBookValue` cloud sync; records `has_eaten` and up to 6 sorted 4-ingredient combinations per dish. |
| **Plant Registry** | `plantregistrydata.lua` (`ThePlantRegistry`), `components/plantregistryupdater.lua` | `DataDumper` `"plantregistry"` file + `TheInventory:SetPlantRegistryValue`; stores hex growth-stage bitmasks for 14 crops + 4 weeds, 12 fertilizers, and zipped personal-best `TakeOversizedPicture` snapshots. |

## 4. FX, Audio Bus Mixing, and Post-Processing Shaders

- **Declarative FX & Particle Emitters (`fx.lua`, `prefabs/fx.lua`, `emitters.lua`)**: `scripts/fx.lua` declares
  **468** bank/build/anim/sound/tint effect specs turned into prefabs by `prefabs/fx.lua`. `EmitterManager` ticks
  geometric particle emitters (`Disc`, `Circle`, `Ring`, `Sphere`, `Box`, `Area`, `2DTri`) during `PostUpdate()`
  (paused when `TheNet:IsServerPaused()`).
- **10-Bus Priority Audio Mixer (`mixer.lua`, `mixes.lua`, `preloadsounds.lua`)**: `TheMixer` maintains a
  priority-sorted stack of `Mix` snapshots across 10 FMOD buses (`ambience`, `cloud`, `soundtrack`, `voice`,
  `movement`, `creature`, `player`, `HUD`, `sfx`, `everything_else_muted`), crossfading snapshots (`normal`, `high`,
  `pause`, `serverpause` [`INT_MAX`], `death`, `moonstorm`, `supernova`) and sweeping high/low-pass DSP filters
  (`0..25000 Hz`).
- **Ordered Shader Pass Chain (`postprocesseffects.lua`, `shadeeffects.lua`)**: *(Note: there is no `shaders.lua`;
  `lighting.lua` is 0 bytes.)* Dedicated servers stub `PostProcessor`; clients build and order six post-process
  stages:

```text
ZoomBlur -> Bloom (blurh + blurv) -> Distort (fisheye) -> ColourCube (3 LUT pairs + shockwaves)
  -> Lunacy -> MoonPulse / MoonPulseGrading
```

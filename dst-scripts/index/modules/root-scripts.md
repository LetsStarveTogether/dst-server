# Root Scripts Module Map

The `scripts/` root contains **225 tracked files** (**224 `.lua` modules** totaling ~311k lines plus
`controller.vdf`). Unlike subdirectories that hold homogeneous plugin assets (`prefabs/`, `components/`,
`stategraphs/`), the root holds the VM entrypoints, OOP runtime, network/RPC registries, serialization codecs, and
master static datasets.

```mermaid
flowchart LR
    Boot["Boot & VMs (19)\nmain / mainfunctions\ngamelogic / worldgen_main"]
    Core["ECS, AI & Physics (12)\nentityscript / prefabs\nstategraph / brain"]
    Boot --> Core
    Core --> Act["Actions & Gameplay (34)\nactions / componentactions\nrecipes / cooking"]
    Boot --> Net["Network & Shards (8)\nnetvars / networkclientrpc\nnetworking / shardnetworking"]
    Boot --> Persist["Persistence & Profile (26)\ndumper / shardindex\nsavefileupgrades / profile"]
    Boot --> UI["Frontend & Media (25)\nfrontend / input / fx\nmixer / postprocesseffects"]
    Boot --> Data["Static Data & I18n (63)\nconstants / tuning / strings*\nspeech_* / skin_* / clothing"]
    Boot --> World["Tiles & WorldSettings (18)\ntiledefs / tilemanager\nworldsettings_overrides"]
    Boot --> ModDbg["Mods & Debug (20)\nmods / modindex / modutil\nconsolecommands / reload"]
```

## Module Group Summary

| # | Functional Group | Files | Primary Role | Subsystem Guide |
| ---: | --- | ---: | --- | --- |
| 1 | Bootstrap, VMs, OOP, and Lifecycle | 19 | Main VM boot, loop, scheduler, `Class`, `strict` | [Boot and VMs](../runtime/boot-and-vms.md) |
| 2 | Entity Core, Prefabs, AI, and Physics | 12 | `EntityScript`, `Prefab`, `StateGraph`, `Brain`, `BT` | [Entities](../entities/README.md), [AI](../ai/README.md) |
| 3 | Actions, Crafting, Cooking, and Stageplay | 34 | `ACTIONS`, collectors, `Recipe2`, Crock Pot, stage acts | [Action Pipeline](../entities/action-pipeline.md) |
| 4 | Frontend UI, Input, Popups, and Haptics | 12 | `TheFrontEnd`, `TheInput`, `POPUPS`, Steam Input VDF | [Input, Screens, and HUD](../frontend/input-screens-hud.md) |
| 5 | Networking, RPC, Shards, and Commands | 8 | `net_*`, `RPC`, `Shard_*`, slash commands, voting | [Networking and RPC](../runtime/networking-and-rpc.md) |
| 6 | Persistence, Saves, Compendium, and Stats | 26 | `ShardIndex`, save upgrades, profile, cookbook, WXP | [Engine and Persistence](../runtime/engine-and-persistence.md) |
| 7 | Worldgen Entry, Tiles, Ocean, and Settings | 18 | `worldgen_main`, tile IDs, noise tiles, world overrides | [Worldgen Pipeline](../world/worldgen-pipeline.md) |
| 8 | Constants, Tuning, Math, and Serialization | 15 | `constants`, `TUNING`, `DataDumper`, `json`, vectors | [Data, Skins, and Media](../frontend/data-skins-media.md) |
| 9 | Localization, Strings, and Survivor Speech | 27 | `STRINGS`, `.po` translator, 17 `speech_*.lua` tables | [Data, Skins, and Media](../frontend/data-skins-media.md) |
| 10 | Skins, Cosmetics, Wardrobe, and Barter | 21 | `PREFAB_SKINS`, `CLOTHING`, rarity/trade helpers | [Data, Skins, and Media](../frontend/data-skins-media.md) |
| 11 | Audio, FX, Shaders, Camera, and Fonts | 13 | 468 FX defs, `EmitterManager`, `TheMixer`, shaders | [Data, Skins, and Media](../frontend/data-skins-media.md) |
| 12 | Modding API and Mod Lifecycle | 4 | `ModManager`, `KnownModIndex`, `env.Add*` hooks | [Mods and Host Bridge](../runtime/mods-and-host-bridge.md) |
| 13 | Console, Debugging, Profiling, and Reload | 16 | `c_*` / `d_*` commands, hot-reload, stacktrace, profiler | [Mods and Host Bridge](../runtime/mods-and-host-bridge.md) |

## 1. Bootstrap, VMs, OOP, and Lifecycle (19 Files)

Every file below executes during VM initialization or defines foundational language primitives.

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `main.lua` | `MAIN`, `loadfn`, `ModSafeStartup` | Main Sim VM entry: loader setup, core `require` chain, mod startup, global entities. |
| `mainfunctions.lua` | `Start`, `SaveGame`, `SpawnPrefab`, `SimReset` | Engine-facing global callbacks for entity lifecycle, asset loading, saves, and resets. |
| `gamelogic.lua` | `DoResetAction`, `DoInitGame`, `PopulateWorld` | Async index load chain, world load/gen routing, world hydration, player activation. |
| `update.lua` | `Update`, `StaticUpdate`, `WallUpdate`, `PostUpdate` | Per-tick and per-frame simulation dispatchers across paused and unpaused states. |
| `scheduler.lua` | `scheduler`, `staticScheduler`, `Task`, `Periodic` | Cooperative coroutine threads and tick-bucketed timer callbacks (`DoTaskInTime`). |
| `class.lua` | `Class`, `ClassRegistry`, `makereadonly` | Single-inheritance OOP with optional property-setter tables (`props`) and leak tracking. |
| `metaclass.lua` | `MetaClass` | `newproxy(true)` userdata-backed class wrapper supporting Lua 5.1 `__gc` and `__len`. |
| `strict.lua` | `global` | Locks `_G` metatable against undeclared global reads or writes inside functions. |
| `events.lua` | `EventProcessor`, `EventHandler` | Lightweight non-entity pub/sub event router used by `TheInput` and UI handlers. |
| `config.lua` | `TheConfig` | Platform and developer boolean feature-flag registry. |
| `platformpostload.lua` | Platform hooks | Applies console/platform-specific overrides after core modules load. |
| `dlcsupport.lua` | `IsDLCEnabled`, `SetDLCEnabled` | Legacy RoG/character registration and asset path helpers for the Main VM. |
| `versioning.lua` | `UPDATENAME`, `GAMEIDS` | Content release metadata and update identifiers. |
| `versioning_prefabs.lua` | Prefab subversion | Build-pipeline version stamp appended to display version strings. |
| `versioning_skins.lua` | Skin subversion | Auto-generated version stamp for exported account item datasets. |
| `globalvariableoverrides.lua` | Hook script | Blank upstream hook required at `main.lua:372`; patched by `dst-server` to bootstrap driver. |
| `globalvariableoverrides_clean.lua` | Template | Empty 0-byte clean template variant of `globalvariableoverrides.lua`. |
| `globalvariableoverrides_monkey.lua` | Preset | Dev override preset forcing `MODS_ENABLED = true` and skipping mod warning screens. |
| `globalvariableoverrides_pax_server.lua` | Preset | Demo server override setting a 2-hour `SERVER_TERMINATION_TIMER`. |

## 2. Entity Core, Prefabs, AI, and Physics (12 Files)

These modules implement the Lua side of DST's hybrid C++/Lua Entity-Component-StateGraph architecture.

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `entityscript.lua` | `EntityScript` | Lua wrapper around C++ `Entity`: components, tags, events, tasks, SG/Brain, persistence. |
| `entityscriptproxy.lua` | `EntityScriptProxy`, `ProxyClass` | Metatable proxy wrapping `EntityScript` for client-side optimistic stack size previews. |
| `entityreplica.lua` | `REPLICATABLE_COMPONENTS` | Tag-gated (`_cmp` / `__cmp`) client/server `inst.replica.*` attachment and validation. |
| `prefabs.lua` | `Prefab`, `Asset` | Descriptor classes pairing constructor functions, asset manifests, and prefab dependencies. |
| `prefablist.lua` | `PREFABFILES` | Master array of 1,559 prefab module names under `scripts/prefabs/` loaded at startup. |
| `prefabutil.lua` | `MakePlacer`, `MakeDeployableKitItem` | Factory helpers generating client placement ghosts and structure kit item prefabs. |
| `standardcomponents.lua` | `MakeSmallBurnable`, `MakeInventoryPhysics`, etc. | Shared `Make*` entity assembly helpers for physics, fire, freezing, hauling, and wax. |
| `componentutil.lua` | `IsEntityDead`, `TryLuckRoll`, VRS checks | Cross-component helpers: combat tag filters, corpse mutation, tile/bridge/VRS queries. |
| `stategraph.lua` | `StateGraph`, `StateGraphInstance`, `SGManager` | Finite state machine runtime, 4-bucket tick scheduler, timelines, and 20 mirrored tags. |
| `brain.lua` | `Brain`, `BrainWrangler`, `BrainManager` | AI decision scheduler with tick-waiter buckets and sleep/limbo brain destruction. |
| `behaviourtree.lua` | `BT`, `BehaviourNode`, `PriorityNode`, etc. | Behaviour tree engine (`READY`/`RUNNING`/`SUCCESS`/`FAILED`) and 22 node classes. |
| `physics.lua` | `PhysicsCollisionCallbacks`, `Launch`, `CollisionMaskBatcher` | C++ collision callback router, item launch physics, and atomic collision mask builder. |

## 3. Actions, Crafting, Cooking, and Stageplay (34 Files)

These modules define interactive verbs, crafting/cooking rules, container slot schemas, and character subsystems.

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `actions.lua` | `Action`, `ACTIONS` (308 actions) | Action schema (`priority`, `distance`, `instant`, `canforce`, `fn`) and server handlers. |
| `bufferedaction.lua` | `BufferedAction` | Bound `(doer, target, action, invobject, pos, recipe)` execution context and callbacks. |
| `componentactions.lua` | `COMPONENT_ACTIONS`, `CollectActions` | Maps 221 component byte IDs across `SCENE`, `USEITEM`, `POINT`, `EQUIPPED`, `INVENTORY`. |
| `aoeutil.lua` | `AttackTagSet` | Shared tag-filter builder and geometric AoE targeting helpers. |
| `equipslotutil.lua` | `EquipSlot` | Maps `EQUIPSLOTS` names to compact network byte IDs (`EQUIPSLOT_IDS`). |
| `firelevel.lua` | `FireLevel` | Fuel tier thresholds, burn rates, light radii, and heat output descriptors. |
| `giantutils.lua` | `GetWanderAwayPoint` | Off-screen land/shore retreat point solver for seasonal bosses. |
| `curse_monkey_util.lua` | Monkey curse helpers | Accursed Trinket count thresholds transforming players into/out of `wonkey`. |
| `messagebottletreasures.lua` | Treasure generator | Weighted sunken chest loot tables and layout builder for Message in a Bottle maps. |
| `recipe.lua` | `Recipe2`, `DeconstructRecipe`, `AllRecipes` | Recipe class, deterministic `rpc_id` assignment, and character/tech ingredient types. |
| `recipes.lua` | 958 `Recipe2` + 150 `DeconstructRecipe` | Official crafting recipe registrations and `PROTOTYPER_DEFS` station mappings. |
| `recipes_filter.lua` | `CRAFTING_FILTERS`, `CRAFTING_FILTER_DEFS` | 26 crafting menu filter tabs and default recipe ordering. |
| `techtree.lua` | `TechTree`, `AVAILABLE_TECH`, `BONUS_TECH` | 41 crafting tech axes and `CanPrototypeRecipe` comparison logic. |
| `crafting_sorting.lua` | `DefaultSort`, `CraftableSort`, etc. | `MetaClass` sorters powering the 4 sort modes in Redux `CraftingMenuWidget`. |
| `craftingmenuprofile.lua` | `TheCraftingMenuProfile` | Persists pinned recipes, pin pages, favorites, and sort preferences per user. |
| `containers.lua` | `containers` (103 `params.*` defs) | Slot coordinates, UI anims, `itemtestfn` predicates, and action buttons for containers. |
| `cooking.lua` | `AddIngredientValues`, `CalculateRecipe` | Crock Pot 4-slot tag aggregator and max-priority weighted recipe resolver. |
| `preparedfoods.lua` | 68 universal dishes | Standard Crock Pot dish predicates, priorities, cook times, and stat values. |
| `preparedfoods_warly.lua` | 11 Warly dishes | Portable Crock Pot exclusive gourmet dish definitions. |
| `preparednonfoods.lua` | 2 non-food crafts | Crock Pot non-edible outputs (`batnosehat`, `dustmeringue`). |
| `spicedfoods.lua` | `GenerateSpicedFoods` (316 variants) | Cross-product generator for garlic, sugar, chili, and salt spiced dishes. |
| `wintersfeastcookedfoods.lua` | Festive dishes | Winter's Feast holiday feast table food properties. |
| `writeables.lua` | `writeables` | Editable sign/gravestone UI layout presets and prompt buttons. |
| `signgenerator.lua` | `GenerateRandomDescription` | Mad-libs procedural epitaph/sign text generator for worldgen skeletons. |
| `skilltreedata.lua` | `SkillTreeData`, `TheSkillTree` | Insight XP thresholds (15 pts / 68 days), skill selection persistence, and server sync. |
| `wx78_moduledefs.lua` | 23 WX-78 circuits, 42 scan defs | ALPHA/BETA/GAMMA circuit definitions and `wx78_scanner_item` creature mappings. |
| `yotb_costumes.lua` | `YOTB_COSTUMES` | Year of the Beefalo contest themes and 4-piece beefalo costume scoring tables. |
| `yotb_sewing.lua` | Sewing helpers | Pattern fragment ingredient checks for YOTB beefalo costume sewing. |
| `play_commonfn.lua` | Choreography helpers | Stageplay actor positioning, emote cues, narrator birds, and blackout helpers. |
| `play_generalscripts.lua` | General skits | Character solo monologues and cross-survivor stage banter acts. |
| `play_the_doll.lua` | *"The Doll"* | Multi-act Charlie/Maxwell lore stageplay script and costume requirements. |
| `play_the_princess_yoth.lua` | *"The Princess"* | Year of the Knight/Horse stageplay script and costume definitions. |
| `play_the_vault.lua` | *"The Vault"* | Ancient Vault lore stageplay script and costume definitions. |
| `play_the_veil.lua` | *"The Veil"* | Rift and Shadow lore stageplay script and costume definitions. |

## 4. Frontend UI, Input, Popups, and Haptics (12 Files)

| File | Key Globals / Exports | Role |
| --- | --- | --- |
| `frontend.lua` | `FrontEnd`, `TheFrontEnd` | Screen stack (`screenroot`/`overlayroot`), focus navigation, 4 fade modes, error lock. |
| `input.lua` | `Input`, `TheInput` | Engine input wrapper, UI-before-gameplay precedence, mouse raycast, 7 controller schemes. |
| `controller.vdf` | Steam Input VDF | Valve Steam Input action-set and controller binding manifest (non-Lua file). |
| `haptics.lua` | `HapticEffects` | Maps FMOD sound events to DualSense and controller vibration intensities. |
| `popupmanager.lua` | `POPUPS` | Bidirectional client/server modal popup open/close synchronization over RPCs. |
| `motdmanager.lua` | `MotdManager` | Fetches and caches Main Menu Message-of-the-Day JSON and box-art textures. |
| `loadingtipsdata.lua` | `TheLoadingTips` | Weighted category selector and persistence for loading-screen tips. |
| `splitscreenutils_pc.lua` | Splitscreen stubs | PC single-viewport stubs matching console splitscreen predicate signatures. |
| `characterutil.lua` | Portrait helpers | Resolves survivor oval portraits, avatars, hero nameplates, and skilltree backgrounds. |
| `emotes.lua` | `COMMON_EMOTES` | Built-in emote command definitions (`/wave`, `/sit`, `/squat`) and radial categories. |
| `upsell.lua` | `UpdateGamePurchasedState` | Demo/trial purchase verification and upsell dialog triggers. |
| `feedback.lua` | `StartFeedback` | Captures screenshot via `TheScreenshotter` and pushes `FeedbackScreen`. |

## 5. Networking, RPC, Shards, and Commands (8 Files)

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `netvars.lua` | `net_event`, `GetIdealUnsignedNetVarForCount` | Lua wrappers around 13 C++ `net_*` replicated primitives and edge-triggered pulses. |
| `networkclientrpc.lua` | `RPC` (136), `CLIENT_RPC` (15), `SHARD_RPC` (15) | Alphabetical ID assignment, untrusted input validators, rate limits, `RPC_Timeline` queue. |
| `networking.lua` | `StartDedicatedServer`, `Networking_*`, rollback | Server/client session setup, spawn/skin validation, chat hooks, snapshot rollback/reset. |
| `shardnetworking.lua` | `Shard_UpdateWorldState`, `Shard_*` | Master/secondary shard state sync, migration portal binding, cross-shard item transfers. |
| `usercommands.lua` | `UserCommands`, `AddUserCommand` | Slash/menu command registry (`smallhash`), privilege checks (`ADMIN`/`MODERATOR`/`USER`). |
| `builtinusercommands.lua` | `/kick`, `/ban`, `/rollback`, `/rescue`, etc. | Built-in moderation, roll, emote, rescue, rollback, and world-regeneration commands. |
| `voteutil.lua` | `VoteUtil` | Majority and unanimous quorum calculators for multiplayer command polls. |
| `chathistory.lua` | `ChatHistory` | Ring buffer formatting and storing chat, whispers, announcements, and roll/vote logs. |

## 6. Persistence, Saves, Compendium, and Stats (26 Files)

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `shardindex.lua` | `ShardIndex`, `ShardGameIndex` | Current v5 per-shard metadata (`shardindex`), session binding, and override merging. |
| `shardsaveindex.lua` | `ShardSaveIndex`, `ShardSaveGameIndex` | Multi-slot frontend cluster manager (`shardsaveindex`) and `.meta` preview reader. |
| `saveindex.lua` | `SaveIndex`, `SaveGameIndex` | Deprecated legacy v4 monolithic index kept read-only for pre-cluster save migration. |
| `savefileupgrades.lua` | `UpgradeSaveFile` (`VERSION = 5.27`) | Sequential world `savedata`, `ShardIndex`, and preset upgrade migrations + retrofit flags. |
| `playerprofile.lua` | `PlayerProfile`, `Profile` | JSON client profile (`settings.ini` proxy, controls, skin presets, custom world presets). |
| `playerdeaths.lua` | `Morgue` | Local survivor obituary log backing the Compendium Morgue panel. |
| `playerhistory.lua` | `PlayerHistory` | Tracks co-op players encountered across sessions for the Encounters panel. |
| `serverpreferences.lua` | `ServerPreferences` | Persists favorited, hidden, and profanity-filtered servers in the browser. |
| `generickv.lua` | `TheGenericKV` | Persistent key-value store synced to `TheInventory` (tracks boss kills for skill locks). |
| `klump.lua` | `LoadKlumpFile` | Runtime cipher loader decrypting locked event assets through `TheSim`. |
| `klump_files.lua` | `KLUMP_FILES` | Auto-generated manifest of encrypted `klump/` files (currently `{}`). |
| `cookbookdata.lua` | `TheCookbook` | Persists and cloud-syncs discovered Crock Pot recipes and up to 6 ingredient sets each. |
| `plantregistrydata.lua` | `ThePlantRegistry` | Persists hex growth-stage bitmasks for crops/weeds, fertilizers, and giant crop photos. |
| `scrapbook_prefabs.lua` | `PREFABS` whitelist | Curated prefab inclusion map driving `d_createscrapbookdata()` generation. |
| `scrapbookpartitions.lua` | `TheScrapbookPartitions` | Packs per-character inspection and view flags into sixteen 32-bit `TheInventory` buckets. |
| `achievements.lua` | `Achievements` | Steam and PlayStation trophy ID definitions. |
| `eventachievements.lua` | `EventAchievements` | Progress tracker for The Forge and The Gorge festival quests. |
| `progressionconstants.lua` | Legacy XP table | Single-player survivor XP curve and unlock order constants. |
| `wxputils.lua` | WXP helpers | Festival event level curves and progress bar formatters. |
| `gamemodes.lua` | `GAME_MODES` | Registry for `survival`, `wilderness`, `endless`, `lavaarena`, and `quagmire` rules. |
| `lavaarena_achievements.lua` | Forge achievements | Match achievement predicates for The Forge. |
| `lavaarena_achievement_quest_defs.lua` | Forge quests | Daily and character WXP quest definitions for The Forge. |
| `lavaarena_communityprogression.lua` | `Lavaarena_CommunityProgression` | Community milestone unlock state tracker for The Forge. |
| `quagmire_achievements.lua` | Gorge achievements | Match achievement predicates for The Gorge. |
| `quagmire_recipebook.lua` | `QuagmireRecipeBook` | Cloud-synced Cravings recipe book for The Gorge. |
| `stats.lua` | `PushMetricsEvent` | Telemetry formatter and session metrics emitter. |

## 7. Worldgen Entry, Tiles, Ocean, and Settings (18 Files)

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `worldgen_main.lua` | `WORLDGEN_MAIN`, `GenerateNew` | Isolated Worldgen VM entry: decodes `GEN_PARAMETERS`, runs up to 5 generation attempts. |
| `dlcsupport_worldgen.lua` | `SetDLCEnabled` | Lightweight DLC flag shim for the isolated Worldgen VM. |
| `worldentities.lua` | `AddWorldEntities` | Injects mandatory shard singletons (`POCKETDIMENSIONCONTAINER_DEFS`) at `(0, 0)`. |
| `worldsettings_overrides.lua` | `Pre`, `Post` override tables | Applies runtime `WORLDSETTINGS_GROUP` sliders to `TUNING` (`Pre`) and `TheWorld` (`Post`). |
| `worldsettingsutil.lua` | `WorldSettings_Timer_*` | Binds `childspawner`/`spawner`/`pickable` onto `worldsettingstimer` for live rescaling. |
| `custompresets.lua` | `CustomPresetManager` | Loads and saves user `.wgp` (WorldGen) and `.wsp` (WorldSettings) JSON presets. |
| `tilemanager.lua` | `TileManager`, `WORLD_TILES` | Partitions 16-bit tile IDs into `LAND`, `NOISE`, `OCEAN`, and `IMPASSABLE` ranges. |
| `tiledefs.lua` | Master tile list | Registers impassable, 7 ocean, `OCEAN_ICE`, ~60 land/cave/vault, and 9 `NOISE` tiles. |
| `tilegroups.lua` | `TileGroupManager` groups | Defines `LandTiles`, `OceanTiles`, `DockTiles`, and `TemporaryTiles` (`undertile`-backed). |
| `worldtiledefs.lua` | `GroundTiles`, `PlayFootstep` | Registers tile textures/shaders into `MapLayerManager` and maps turf items + footsteps. |
| `falloffdefs.lua` | Shore/void falloffs | Registers cliff, shore, and void edge falloff textures. |
| `groundcreepdefs.lua` | Creep overlays | Registers spider web and moon ground creep textures. |
| `noisetilefunctions.lua` | 9 `*_NOISE` resolvers | Deterministic `(noise < threshold)` FBM tile selectors for `WorldSim`. |
| `maputil.lua` | `StaticLayoutPlacer`, geometry | Topology queries and spiral void scanner stamping runtime layouts (`vault_*`) into Caves. |
| `ocean_util.lua` | `SinkEntity`, `SpawnAttackWaves` | Drowning/sinking resolution across boats/docks/ice, shore search, and wave spawning. |
| `prefabswaps.lua` | `PrefabSwaps` | Starting resource variant selector (`grass`/`grassgekko`, `sapling`/`twiggytree`, berries). |
| `regrowthutil.lua` | `CalculateFiveRadius` | Computes minimum regrowth spacing radius from Voronoi room area and prefab density. |
| `traps.lua` | Legacy stub | 1-line deprecated notice pointing to `scripts/scenarios/`. |

## 8. Constants, Tuning, Math, and Serialization (15 Files)

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `constants.lua` | `FRAMES`, `CONTROL_*`, `COLLISION`, `SPECIAL_EVENTS` | Engine/gameplay enums: controls, collision masks, render layers, equip slots, UI colors. |
| `tuning.lua` | `TUNING`, `Tune`, `AddTuningModifier` | ~9,800-line balance table with dynamic modifier metatable hooks. |
| `tuning_override.lua` | Legacy no-op table | 42 legacy single-player worldgen override stubs superseded by `worldsettings_overrides`. |
| `dumper.lua` | `DataDumper` | Serializes Lua tables into `"return {...}"` chunks using C++ `TheSim` fast save buffers. |
| `json.lua` | `json.encode`, `encode_compliant`, `decode` | Modified JSON4Lua (note: `encode` escapes `\'`; `decode` evaluates strings via `loadstring`). |
| `util.lua` | `deepcopy`, `shuffleArray`, `RunInSandbox` | Core table/string/color helpers and bytecode-rejecting sandbox loader. |
| `simutil.lua` | `FindEntity`, `FindClosestPlayer`, `ErodeAway` | Live-sim spatial entity queries, inventory atlas lookup, and fade-out removal. |
| `fileutil.lua` | `CheckFiles`, `EraseFiles` | Async batch persistent-file existence probes and cleanup helpers. |
| `mathutil.lua` | `Lerp`, `Remap`, `Clamp`, `DiffAngle` | Scalar interpolation, clamping, biased rounding, and angle wrap helpers. |
| `math2d.lua` | 2D geometry | Point, segment, circle, triangle, and AABB intersection primitives. |
| `easing.lua` | Penner curves | Easing functions (`inOutCubic`, `outQuad`, `inExpo`, etc.) for UI, audio, and weather. |
| `vector3.lua` | `Vector3`, `Point` | 3D vector class (`x, y, z`) with operator overloads and distance/dot/cross methods. |
| `vecutil.lua` | `VecUtil_*` | Allocation-free 2D `(x, z)` tuple math returning multiple Lua values. |
| `vec3util.lua` | `Vec3Util_*` | Allocation-free 3D `(x, y, z)` tuple math returning multiple Lua values. |
| `datagrid.lua` | `DataGrid` | 1D-array-backed 2D `(width, height)` grid used by `dockmanager`, `oceanicemanager`, farming. |

## 9. Localization, Strings, and Survivor Speech (27 Files)

| Script(s) | Key Globals / Exports | Role |
| --- | --- | --- |
| `strings.lua` | `STRINGS` (673 sub-tables) | Master English UI, item, action, recipe, scrapbook, and PUA controller/emoji string tree. |
| `strings_pretranslated.lua` | `STRINGS.PRETRANSLATED` | Native UTF-8 language-switch prompt text available before `.po` loading. |
| `strings_stageactor.lua` | `STRINGS.STAGEACTOR` | Survivor stageplay monologues and act lines. |
| `stringutil.lua` | `subfmt`, `GetDescription`, `GetActionString` | Dynamic description/examine formatter and Wortox/Webber/Wonkey speech transforms. |
| `dlcsupport_strings.lua` | `ConstructAdjectivedName` | Locale-aware prefix/suffix adjective combiner for wet, withered, or smoldering items. |
| `translator.lua` | `LanguageTranslator`, `TranslateStringTable` | Gettext `.po` v2 (`msgctxt`) parser mutating `STRINGS` in-place. |
| `wordfilter.lua` | Dictionary table | 209 `smallhash` exact words + 13 Klei-encoded loose substrings for `ProfanityFilter`. |
| `createstringspo.lua` | Offline exporter | Build tool generating `languages/strings.pot` from `STRINGS` and `speech_*.lua`. |
| `createstringspo_dlc.lua` | Legacy exporter | Legacy DLC-aware `.pot` template generator. |
| `fix_character_strings.lua` | Offline normalizer | CLI maintenance script aligning key order across survivor speech files. |
| `speech_wilson.lua` | Fallback speech tree | Master examination and status speech table (also fallback for missing character lines). |
| `speech_<survivor>.lua` (x16) | Character speech trees | `walter`, `wanda`, `warly`, `wathgrithr`, `waxwell`, `webber`, `wendy`, `wickerbottom`, `willow`, `winona`, `wolfgang`, `woodie`, `wormwood`, `wortox`, `wurt`, `wx78` *(Wes uses mime strings in `strings.lua`; Wonkey filters via `stringutil.lua`)*. |

## 10. Skins, Cosmetics, Wardrobe, and Barter (21 Files)

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `prefabskins.lua` | `PREFAB_SKINS`, `PREFAB_SKINS_IDS` | Maps prefabs to skin lists and deterministic numeric indices sent in crafting RPCs. |
| `prefabskin.lua` | `CreatePrefabSkin`, `*_init_fn`/`*_clear_fn` | Runtime skin prefab factory, symbol/icon/sound swaps, and torso-tuck clothing tables. |
| `skins_defs_data.lua` | Boot registration | Registers restricted skin builds into C++ `TheInventory:AddRestrictedBuildFromLua`. |
| `skin_assets.lua` | `skin_assets` | Dynamic `INV_IMAGE` and `DYNAMIC_ANIM` / `PKGREF` asset list for stateful item skins. |
| `skin_strings.lua` | `STRINGS.SKIN_*` | Localized skin names, quotes, descriptions, set titles, and tag categories. |
| `skin_gifts.lua` | `SKIN_GIFT_TYPES`, `SKIN_GIFT_POPUPDATA` | Maps Twitch/crossover/event drops to `ThankYouPopup` splash atlases. |
| `skin_affinity_info.lua` | `SKIN_AFFINITY_INFO` | Character-to-skin collection affinity groupings. |
| `skin_set_info.lua` | `SKIN_SET_INFO` | Ensemble skin set bonus definitions. |
| `skinsutils.lua` | `SKIN_RARITY_COLORS`, `GetSkinData` | 17-tier rarity colors/order, ownership checks, IAP pack resolvers, icon helpers. |
| `skinsfiltersutils.lua` | Explorer predicates | Ownership, weaveable, rarity, release-group, and text search filters for `ItemExplorer`. |
| `skinstradeutils.lua` | Trade Inn helpers | Item eligibility and recipe matching for the Trade Inn minigame/barter screen. |
| `trade_recipes.lua` | `TRADE_RECIPES` | Rarity-count rules for Trade Inn exchanges. |
| `barterqueue.lua` | `BarterQueue` | Sequential queue controller for batch unraveling duplicate cosmetics into Spools. |
| `clothing.lua` | `CLOTHING` | Survivor cosmetic definitions across `body`, `hand`, `legs`, and `feet` slots. |
| `beefalo_clothing.lua` | `BEEFALO_CLOTHING` | Domesticated beefalo grooming cosmetics (`beef_body`, `horn`, `head`, `feet`, `tail`). |
| `emote_items.lua` | `EMOTE_ITEMS` | Unlockable account emote definitions (`requires_validation = true`). |
| `emoji_items.lua` | `EMOJI_ITEMS` | Unlockable chat emojis mapped to UTF-8 Private Use Area glyphs (`U+F0000+`). |
| `idleanimations_items.lua` | `IDLEANIMATIONS_ITEMS` | Unlockable character idle animation definitions (currently `{}`). |
| `misc_items.lua` | `MISC_ITEMS` | Account items across 8 types: beards, boxes, emojis, loading art, portraits, flairs, packs. |
| `item_blacklist.lua` | `ITEM_DISPLAY_BLACKLIST` | Hides internal/sub-entity skin variants (`*_builder`, `*_upgraded_*`) from UI grids. |
| `entitlementlookups.lua` | `ENTITLEMENTLOOKUPS` | Maps 6-char PlayStation Store entitlement IDs to DST pack items. |

## 11. Audio, FX, Shaders, Camera, and Fonts (13 Files)

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `fx.lua` | 468 FX specs | Declarative bank/build/anim/sound/tint/bloom FX array instantiated by `prefabs/fx.lua`. |
| `emitters.lua` | `EmitterManager`, `Create*Emitter` | Particle emitter lifecycle (`PostUpdate`) and disc/ring/sphere/box/triangle generators. |
| `mixer.lua` | `Mixer`, `Mix`, `TheMixer` | 10-bus FMOD priority snapshot stack, crossfader, and high/low-pass DSP filter controller. |
| `mixes.lua` | Named audio mixes | Registers `normal`, `high`, `start`, `pause`, `serverpause`, `death`, `moonstorm`, etc. |
| `preloadsounds.lua` | `PreloadSounds` | Preloads ~196 `.fev`/`.fsb` sound banks plus active festival frontend music. |
| `postprocesseffects.lua` | `PostProcessor` pipeline | Configures `ZoomBlur -> Bloom -> Distort -> ColourCube -> Lunacy -> MoonPulse` passes. |
| `shadeeffects.lua` | `ShadeEffectUpdate` | Configures C++ `ShadeRenderer` tree-canopy ground shadows (`images/tree.tex`). |
| `lighting.lua` | Empty stub | 0-byte legacy placeholder file. |
| `camerashake.lua` | `CameraShake`, `CAMERASHAKE` | Linearly decaying directional screen-shake interpolator driven by `FollowCamera`. |
| `fonts.lua` | `FONTS`, 21 `*FONT` globals | Font zip descriptors and PUA fallback chains (`CONTROLLERS -> EMOJIFONT -> FALLBACK`). |
| `fonthelper.lua` | `AddFontAssets` | Appends `Asset("FONT", ...)` dependencies from font tables. |
| `guitartab_dsmaintheme.lua` | Guitar tab notes | DST main theme tablature sequence for `c_guitartab()`. |
| `notetable_dsmaintheme.lua` | Shell note table | DST main theme pitch/duration table for Singing Shell debug arrangement. |

## 12. Modding API and Mod Lifecycle (4 Files)

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `mods.lua` | `ModWrangler`, `ModManager` | Priority-sorted mod loader, `env` sandbox builder (`GLOBAL = _G`), post-init dispatcher. |
| `modindex.lua` | `ModIndex`, `KnownModIndex` | Scans `mods/`, sandboxes `modinfo.lua`, tracks crash-recovery `boot_modindex` & overrides. |
| `modutil.lua` | `InsertPostInitFunctions` | Populates `env.Add*` modding API (`AddPrefabPostInit`, `AddComponentPostInit`, `AddRecipe2`). |
| `modcompatability.lua` | Preset upgrader | Upgrades legacy v1 mod worldgen level/preset tables to v2 format. |

## 13. Console, Debugging, Profiling, and Reload (16 Files)

| Script | Key Globals / Exports | Role |
| --- | --- | --- |
| `consolecommands.lua` | `c_*` commands, `c_remote` | Always-loaded admin/console helpers (`c_spawn`, `c_save`, `c_rollback`, `c_regenerateworld`). |
| `consolescreensettings.lua` | `ConsoleScreenSettings` | Persists console command history and local/remote execution toggle. |
| `debugcommands.lua` | 180 `d_*` commands | Non-production (`CHEATS_ENABLED`) test rigs, boss setups, and `d_createscrapbookdata()`. |
| `debugkeys.lua` | `DoDebugKey`, `DoDebugMouse` | Developer keyboard/mouse cheat shortcuts and ImGui `DebugNodes` bindings. |
| `debugmenu.lua` | `MenuOption`, `Submenu` | Hierarchical menu model backing `DebugMenuScreen`. |
| `debugtools.lua` | `dumptable`, `Dbg`, `table.inspect` | Always-loaded stack/local/userdata introspection and debug line drawing helpers. |
| `debughelpers.lua` | `DumpEntity`, `DumpComponent`, `DumpUpvalues` | Live entity, component, and closure upvalue dumpers. |
| `debugprint.lua` | `AddPrintLogger` | Wraps `print` to fan out output to `TheSim:LuaPrint` and Ctrl+L on-screen console log. |
| `debugsounds.lua` | `SOUNDDEBUG_ENABLED` hooks | Intercepts `SoundEmitter` calls to spatialize and render active 3D/UI sounds on screen. |
| `inspect.lua` | `inspect` | Third-party recursive Lua table pretty-printer. |
| `stacktrace.lua` | `StackTrace`, `getdebuglocals` | Formats crash stack traces with per-frame local variable and table dumps. |
| `knownerrors.lua` | `ERRORS`, `known_assert` | Maps recoverable disk/config/customcommand errors to localized dialog messages. |
| `profiler.lua` | `newProfiler` | Pure-Lua Pepperfish profiler supporting `"time"` instruction sampling and `"call"` hooks. |
| `perfutil.lua` | `CountEntities`, `GetProfilerMetaData` | Entity census by prefab and JSON metadata builders for profiling captures. |
| `reload.lua` | `DoReload`, `hotswap`, `MonkeyPatchClasses` | Dev hot-reloader updating module tables in-place and re-copying `ClassRegistry` methods. |
| `poc_feedback_stack.lua` | Security regression test | Internal test verifying C++ `CreateFeedback` line-number callstack whitelisting. |

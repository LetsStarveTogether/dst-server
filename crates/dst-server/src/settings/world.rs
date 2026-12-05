// Native world customization choices and defaults.

choices! {
    #[derive(Default)]
    ClusterLanguage {
    #[default]

    En => "en",
    Fr => "fr",
    Es => "es",
    Mex => "mex",
    Tr => "tr",
    De => "de",
    It => "it",
    Pt => "pt",
    Pl => "pl",
    Ru => "ru",
    Ko => "ko",
    Zh => "zh",
    Zht => "zht",
    Zhr => "zhr",
}
}

choices! {
    #[derive(Default)]
    Frequency {
    Never => "never",
    Rare => "rare",
    #[default]
    Default => "default",
    Often => "often",
    Always => "always",
}
}

choices! {
    #[derive(Default)]
    WorldgenFrequency {
    Never => "never",
    Rare => "rare",
    Uncommon => "uncommon",
    #[default]
    Default => "default",
    Often => "often",
    Mostly => "mostly",
    Always => "always",
    Insane => "insane",
}
}

choices! {
    #[derive(Default)]
    SeasonLength {
    Noseason => "noseason",
    Veryshortseason => "veryshortseason",
    Shortseason => "shortseason",
    #[default]
    Default => "default",
    Longseason => "longseason",
    Verylongseason => "verylongseason",
    Random => "random",
}
}

choices! {
    #[derive(Default)]
    YesNo {
    Never => "never",
    #[default]
    Default => "default",
}
}

choices! { EnabledDisabled {
    None => "none",
    Always => "always",
} }

choices! {
    #[derive(Default)]
    Branching {
    Never => "never",
    Least => "least",
    #[default]
    Default => "default",
    Most => "most",
    Random => "random",
}
}

choices! {
    #[derive(Default)]
    RegrowthSpeed {
    Never => "never",
    Veryslow => "veryslow",
    Slow => "slow",
    #[default]
    Default => "default",
    Fast => "fast",
    Veryfast => "veryfast",
}
}

choices! {
    #[derive(Default)]
    EventSetting {
    #[default]

    Default => "default",
    Enabled => "enabled",
}
}

choices! {
    #[derive(Default)]
    DamageSetting {
    Nonlethal => "nonlethal",
    #[default]
    Default => "default",
}
}

choices! {
    #[derive(Default)]
    Day {
    #[default]

    Default => "default",
    Longday => "longday",
    Longdusk => "longdusk",
    Longnight => "longnight",
    Noday => "noday",
    Nodusk => "nodusk",
    Nonight => "nonight",
    Onlyday => "onlyday",
    Onlydusk => "onlydusk",
    Onlynight => "onlynight",
}
}

choices! {
    #[derive(Default)]
    DropEverything {
    #[default]

    Default => "default",
    Always => "always",
}
}

choices! {
    #[derive(Default)]
    ExtraStartingItems {
    Count0 => "0",
    Count5 => "5",
    #[default]
    Default => "default",
    Count15 => "15",
    Count20 => "20",
    None => "none",
}
}

choices! { LayoutMode {
    LinkNodesByKeys => "LinkNodesByKeys",
    RestrictNodesByKey => "RestrictNodesByKey",
} }

choices! {
    #[derive(Default)]
    DamageTaken {
    Always => "always",
    #[default]
    None => "none",
    More => "more",
}
}

choices! {
    #[derive(Default)]
    AutoDetect {
    Never => "never",
    #[default]
    Default => "default",
    Always => "always",
}
}

choices! {
    #[derive(Default)]
    OceanWorldgenFrequency {
    OceanNever => "ocean_never",
    OceanRare => "ocean_rare",
    OceanUncommon => "ocean_uncommon",
    #[default]
    OceanDefault => "ocean_default",
    OceanOften => "ocean_often",
    OceanMostly => "ocean_mostly",
    OceanAlways => "ocean_always",
    OceanInsane => "ocean_insane",
}
}

choices! {
    #[derive(Default)]
    Petrification {
    None => "none",
    Few => "few",
    #[default]
    Default => "default",
    Many => "many",
    Max => "max",
}
}

choices! {
    #[derive(Default)]
    StartingSwaps {
    Classic => "classic",
    #[default]
    Default => "default",
    HighlyRandom => "highly random",
}
}

choices! {
    #[derive(Default)]
    ResetTime {
    None => "none",
    Slow => "slow",
    #[default]
    Default => "default",
    Fast => "fast",
    Always => "always",
}
}

choices! {
    #[derive(Default)]
    SeasonStart {
    #[default]

    Default => "default",
    Winter => "winter",
    Spring => "spring",
    Summer => "summer",
    AutumnSpring => "autumn|spring",
    WinterSummer => "winter|summer",
    AutumnWinterSpringSummer => "autumn|winter|spring|summer",
}
}

choices! {
    #[derive(Default)]
    SpawnMode {
    #[default]

    Fixed => "fixed",
    Scatter => "scatter",
}
}

choices! {
    #[derive(Default)]
    SpecialEvent {
    None => "none",
    #[default]
    Default => "default",
}
}

choices! {
    #[derive(Default)]
    ForestStartLocation {
    #[default]

    Default => "default",
    Plus => "plus",
    Darkness => "darkness",
}
}

choices! {
    #[derive(Default)]
    ForestTaskSet {
    #[default]

    Default => "default",
    Classic => "classic",
}
}

choices! {
    #[derive(Default)]
    WorldSize {
    Small => "small",
    Medium => "medium",
    #[default]
    Default => "default",
    Huge => "huge",
}
}

choices! { LoadedForestIslands {
    Always => "always",
    Never => "never",
    Default => "default",
    Sometimes => "sometimes",
    Often => "often",
} }

choices! {
    #[derive(Default)]
    AtriumSpeed {
    Veryslow => "veryslow",
    Slow => "slow",
    #[default]
    Default => "default",
    Fast => "fast",
    Veryfast => "veryfast",
}
}

choices! {
    #[derive(Default)]
    CaveStartLocation {
    #[default]

    Caves => "caves",
}
}

choices! {
    #[derive(Default)]
    CaveTaskSet {
    #[default]

    CaveDefault => "cave_default",
}
}

choices! { LoadedCaveRoads {
    Never => "never",
} }

choices! {
    #[derive(Default)]
    DiseaseDelay {
    None => "none",
    Random => "random",
    Long => "long",
    #[default]
    Default => "default",
    Short => "short",
}
}

choices! {
    #[derive(Default)]
    QuagmireOverridesStartLocation {
    #[default]

    QuagmireStartlocation => "quagmire_startlocation",
}
}

choices! {
    #[derive(Default)]
    QuagmireOverridesTaskSet {
    #[default]

    QuagmireTaskset => "quagmire_taskset",
}
}

choices! {
    #[derive(Default)]
    LavaArenaOverridesStartLocation {
    #[default]

    Lavaarena => "lavaarena",
}
}

choices! {
    #[derive(Default)]
    LavaArenaOverridesTaskSet {
    #[default]

    LavaarenaTaskset => "lavaarena_taskset",
}
}

sparse_model! {
    #[derive(Default)]
    WorldOverrides {
        required {}
        optional {
        }
    }
}

world_model! { ForestOverrides, LoadedForestOverrides {
    alternatehunt: Frequency,
    angrybees: WorldgenFrequency,
    antliontribute: Frequency,
    autumn: SeasonLength,
    balatro: YesNo,
    bananabush_portalrate: Frequency,
    basicresource_regrowth: EnabledDisabled = EnabledDisabled::None,
    bats_setting: Frequency,
    bearger: Frequency,
    beefalo: WorldgenFrequency,
    beefaloheat: Frequency,
    beequeen: Frequency,
    bees: WorldgenFrequency,
    bees_setting: Frequency,
    berrybush: WorldgenFrequency,
    birds: Frequency,
    boons: WorldgenFrequency,
    branching: Branching,
    brightmarecreatures: Frequency,
    bunnymen_setting: Frequency,
    butterfly: Frequency,
    buzzard: WorldgenFrequency,
    cactus: WorldgenFrequency,
    cactus_regrowth: RegrowthSpeed,
    carrot: WorldgenFrequency,
    carrots_regrowth: RegrowthSpeed,
    catcoon: WorldgenFrequency,
    catcoons: Frequency,
    chess: WorldgenFrequency,
    cookiecutters: Frequency,
    crabking: Frequency,
    crow_carnival: EventSetting,
    darkness: DamageSetting,
    day: Day,
    daywalker2: Frequency,
    deciduousmonster: Frequency,
    deciduoustree_regrowth: RegrowthSpeed,
    deerclops: Frequency,
    dragonfly: Frequency,
    dropeverythingondespawn: DropEverything,
    evergreen_regrowth: RegrowthSpeed,
    extrastartingitems: ExtraStartingItems,
    eyeofterror: Frequency,
    fishschools: Frequency,
    flint: WorldgenFrequency,
    flowers: WorldgenFrequency,
    flowers_regrowth: RegrowthSpeed,
    frograin: Frequency,
    frogs: Frequency,
    fruitfly: Frequency,
    ghostenabled: EnabledDisabled = EnabledDisabled::Always,
    ghostsanitydrain: EnabledDisabled = EnabledDisabled::Always,
    gnarwail: Frequency,
    goosemoose: Frequency,
    grass: WorldgenFrequency,
    grassgekkos: Frequency,
    hallowed_nights: EventSetting,
    has_ocean: bool = true,
    healthpenalty: EnabledDisabled = EnabledDisabled::Always,
    hound_mounds: Frequency,
    houndmound: WorldgenFrequency,
    hounds: Frequency,
    hunger: DamageSetting,
    hunt: Frequency,
    junkyard: YesNo,
    keep_disconnected_tiles: bool = true,
    klaus: Frequency,
    krampus: Frequency,
    layout_mode: LayoutMode = LayoutMode::LinkNodesByKeys,
    lessdamagetaken: DamageTaken,
    liefs: Frequency,
    lightcrab_portalrate: Frequency,
    lightning: Frequency,
    lightninggoat: WorldgenFrequency,
    r#loop: AutoDetect,
    lunarhail_frequency: Frequency,
    lureplants: Frequency,
    malbatross: Frequency,
    marshbush: WorldgenFrequency,
    merm: WorldgenFrequency,
    merms: Frequency,
    meteorshowers: Frequency,
    meteorspawner: WorldgenFrequency,
    moles: WorldgenFrequency,
    moles_setting: Frequency,
    monkeytail_portalrate: Frequency,
    moon_berrybush: WorldgenFrequency,
    moon_bullkelp: WorldgenFrequency,
    moon_carrot: WorldgenFrequency,
    moon_fissure: WorldgenFrequency,
    moon_fruitdragon: WorldgenFrequency,
    moon_hotspring: WorldgenFrequency,
    moon_rock: WorldgenFrequency,
    moon_sapling: WorldgenFrequency,
    moon_spider: Frequency,
    moon_spiders: WorldgenFrequency,
    moon_starfish: WorldgenFrequency,
    moon_tree: WorldgenFrequency,
    moon_tree_regrowth: RegrowthSpeed,
    mosquitos: Frequency,
    mushroom: WorldgenFrequency,
    mutated_bearger: YesNo,
    mutated_bird_gestalt: YesNo,
    mutated_birds: YesNo,
    mutated_buzzard_gestalt: YesNo,
    mutated_deerclops: YesNo,
    mutated_hounds: YesNo,
    mutated_merm: YesNo,
    mutated_spiderqueen: YesNo,
    mutated_warg: YesNo,
    no_joining_islands: bool = true,
    no_wormholes_to_disconnected_tiles: bool = true,
    ocean_bullkelp: WorldgenFrequency,
    ocean_otterdens: WorldgenFrequency,
    ocean_seastack: OceanWorldgenFrequency,
    ocean_shoal: WorldgenFrequency,
    ocean_waterplant: OceanWorldgenFrequency,
    ocean_wobsterden: WorldgenFrequency,
    otters_setting: Frequency,
    palmcone_seed_portalrate: Frequency,
    palmconetree: WorldgenFrequency,
    palmconetree_regrowth: RegrowthSpeed,
    penguins: Frequency,
    penguins_moon: YesNo,
    perd: Frequency,
    petrification: Petrification,
    pigs: WorldgenFrequency,
    pigs_setting: Frequency,
    pirateraids: Frequency,
    ponds: WorldgenFrequency,
    portal_spawnrate: Frequency,
    portalresurection: EnabledDisabled = EnabledDisabled::None,
    powder_monkey_portalrate: Frequency,
    prefabswaps_start: StartingSwaps,
    rabbits: WorldgenFrequency,
    rabbits_setting: Frequency,
    reeds: WorldgenFrequency,
    reeds_regrowth: RegrowthSpeed,
    regrowth: RegrowthSpeed,
    resettime: ResetTime,
    rifts_enabled: AutoDetect,
    rifts_frequency: Frequency,
    roads: YesNo,
    rock: WorldgenFrequency,
    rock_ice: WorldgenFrequency,
    saltstack_regrowth: RegrowthSpeed,
    sapling: WorldgenFrequency,
    season_start: SeasonStart,
    seasonalstartingitems: YesNo,
    shadowcreatures: Frequency,
    sharkboi: Frequency,
    sharks: Frequency,
    spawnmode: SpawnMode,
    spawnprotection: AutoDetect,
    specialevent: SpecialEvent,
    spider_warriors: YesNo,
    spiderqueen: Frequency,
    spiders: WorldgenFrequency,
    spiders_setting: Frequency,
    spring: SeasonLength,
    squid: Frequency,
    stageplays: YesNo,
    start_location: ForestStartLocation,
    summer: SeasonLength,
    summerhounds: YesNo,
    tallbirds: WorldgenFrequency,
    task_set: ForestTaskSet,
    temperaturedamage: DamageSetting,
    tentacles: WorldgenFrequency,
    terrariumchest: YesNo,
    touchstone: WorldgenFrequency,
    trees: WorldgenFrequency,
    tumbleweed: WorldgenFrequency,
    twiggytrees_regrowth: RegrowthSpeed,
    walrus: WorldgenFrequency,
    walrus_setting: Frequency,
    wanderingtrader_enabled: EnabledDisabled = EnabledDisabled::Always,
    wasps: Frequency,
    weather: Frequency,
    wildfires: Frequency,
    winter: SeasonLength,
    winterhounds: YesNo,
    winters_feast: EventSetting,
    wobsters: Frequency,
    world_size: WorldSize,
    #[garde(length(chars, min = 1))]
    wormhole_prefab: String = "wormhole".into(),
    year_of_the_beefalo: EventSetting,
    year_of_the_bunnyman: EventSetting,
    year_of_the_carrat: EventSetting,
    year_of_the_catcoon: EventSetting,
    year_of_the_dragonfly: EventSetting,
    year_of_the_gobbler: EventSetting,
    year_of_the_knight: EventSetting,
    year_of_the_pig: EventSetting,
    year_of_the_snake: EventSetting,
    year_of_the_varg: EventSetting,
} loaded {
    islands: Option<LoadedForestIslands>,
} }

world_model! { CaveOverrides, LoadedCaveOverrides {
    acidrain_enabled: EnabledDisabled = EnabledDisabled::Always,
    atriumgate: AtriumSpeed,
    autumn: SeasonLength,
    banana: WorldgenFrequency,
    basicresource_regrowth: EnabledDisabled = EnabledDisabled::None,
    bat_boss: Frequency,
    bats: WorldgenFrequency,
    bats_setting: Frequency,
    beefaloheat: Frequency,
    berrybush: WorldgenFrequency,
    boons: WorldgenFrequency,
    branching: Branching,
    brightmarecreatures: Frequency,
    bunnymen: WorldgenFrequency,
    bunnymen_setting: Frequency,
    cave_ponds: WorldgenFrequency,
    cave_spiders: WorldgenFrequency,
    cavelight: RegrowthSpeed,
    chess: WorldgenFrequency,
    chest_mimics: Frequency,
    crow_carnival: EventSetting,
    darkness: DamageSetting,
    day: Day,
    daywalker: Frequency,
    dropeverythingondespawn: DropEverything,
    dustmoths: Frequency,
    earthquakes: Frequency,
    evergreen_regrowth: RegrowthSpeed,
    extrastartingitems: ExtraStartingItems,
    fern: WorldgenFrequency,
    fissure: WorldgenFrequency,
    flint: WorldgenFrequency,
    flower_cave: WorldgenFrequency,
    flower_cave_regrowth: RegrowthSpeed,
    fruitfly: Frequency,
    ghostenabled: EnabledDisabled = EnabledDisabled::Always,
    ghostsanitydrain: EnabledDisabled = EnabledDisabled::Always,
    grass: WorldgenFrequency,
    grassgekkos: Frequency,
    hallowed_nights: EventSetting,
    has_ocean: Option<bool>,
    healthpenalty: EnabledDisabled = EnabledDisabled::Always,
    hunger: DamageSetting,
    itemmimics: Frequency,
    keep_disconnected_tiles: Option<bool>,
    krampus: Frequency,
    layout_mode: LayoutMode = LayoutMode::RestrictNodesByKey,
    lessdamagetaken: DamageTaken,
    lichen: WorldgenFrequency,
    liefs: Frequency,
    lightflier_flower_regrowth: RegrowthSpeed,
    lightfliers: Frequency,
    r#loop: AutoDetect,
    marshbush: WorldgenFrequency,
    merms: Frequency,
    molebats: Frequency,
    moles_setting: Frequency,
    monkey: WorldgenFrequency,
    monkey_setting: Frequency,
    moon_spider: Frequency,
    mushgnome: Frequency,
    mushroom: WorldgenFrequency,
    mushtree: WorldgenFrequency,
    mushtree_moon_regrowth: RegrowthSpeed,
    mushtree_regrowth: RegrowthSpeed,
    mutated_birds: YesNo,
    mutated_merm: YesNo,
    mutated_spiderqueen: YesNo,
    nightmarecreatures: Frequency,
    no_joining_islands: Option<bool>,
    no_wormholes_to_disconnected_tiles: Option<bool>,
    pigs_setting: Frequency,
    portalresurection: EnabledDisabled = EnabledDisabled::None,
    prefabswaps_start: StartingSwaps,
    reeds: WorldgenFrequency,
    reeds_regrowth: RegrowthSpeed,
    regrowth: RegrowthSpeed,
    resettime: ResetTime,
    rifts_enabled_cave: AutoDetect,
    rifts_frequency_cave: Frequency,
    rock: WorldgenFrequency,
    rocky: WorldgenFrequency,
    rocky_boss: Frequency,
    rocky_setting: Frequency,
    sapling: WorldgenFrequency,
    season_start: SeasonStart,
    seasonalstartingitems: YesNo,
    shadowcreatures: Frequency,
    slurper: WorldgenFrequency,
    slurtles: WorldgenFrequency,
    slurtles_setting: Frequency,
    snurtles: Frequency,
    spawnmode: SpawnMode,
    spawnprotection: AutoDetect,
    specialevent: SpecialEvent,
    spider_dropper: Frequency,
    spider_hider: Frequency,
    spider_spitter: Frequency,
    spider_warriors: YesNo,
    spiderqueen: Frequency,
    spiders: WorldgenFrequency,
    spiders_setting: Frequency,
    spring: SeasonLength,
    start_location: CaveStartLocation,
    summer: SeasonLength,
    task_set: CaveTaskSet,
    temperaturedamage: DamageSetting,
    tentacles: WorldgenFrequency,
    toadstool: Frequency,
    touchstone: WorldgenFrequency,
    tree_rock: WorldgenFrequency,
    tree_rock_regrowth: RegrowthSpeed,
    trees: WorldgenFrequency,
    twiggytrees_regrowth: RegrowthSpeed,
    weather: Frequency,
    winter: SeasonLength,
    winters_feast: EventSetting,
    world_size: WorldSize,
    wormattacks: Frequency,
    wormattacks_boss: Frequency,
    #[garde(length(chars, min = 1))]
    wormhole_prefab: String = "tentacle_pillar".into(),
    wormlights: WorldgenFrequency,
    worms: WorldgenFrequency,
    year_of_the_beefalo: EventSetting,
    year_of_the_bunnyman: EventSetting,
    year_of_the_carrat: EventSetting,
    year_of_the_catcoon: EventSetting,
    year_of_the_dragonfly: EventSetting,
    year_of_the_gobbler: EventSetting,
    year_of_the_knight: EventSetting,
    year_of_the_pig: EventSetting,
    year_of_the_snake: EventSetting,
    year_of_the_varg: EventSetting,
} loaded {
    roads: Option<LoadedCaveRoads>,
} }

sparse_model! {
    #[derive(Default)]
    QuagmireOverrides {
        required {}
        optional {
            autumn: SeasonLength,
            basicresource_regrowth: EnabledDisabled = EnabledDisabled::None,
            beefaloheat: Frequency,
            boons: WorldgenFrequency = WorldgenFrequency::Never,
            branching: Branching = Branching::Random,
            brightmarecreatures: Frequency,
            crow_carnival: EventSetting,
            darkness: DamageSetting,
            day: Day,
            disease_delay: DiseaseDelay = DiseaseDelay::None,
            dropeverythingondespawn: DropEverything,
            extrastartingitems: ExtraStartingItems,
            ghostenabled: EnabledDisabled = EnabledDisabled::Always,
            ghostsanitydrain: EnabledDisabled = EnabledDisabled::Always,
            hallowed_nights: EventSetting,
            healthpenalty: EnabledDisabled = EnabledDisabled::Always,
            hunger: DamageSetting,
            keep_disconnected_tiles: bool,
            krampus: Frequency,
            layout_mode: LayoutMode = LayoutMode::RestrictNodesByKey,
            lessdamagetaken: DamageTaken,
            #[garde(dive)]
            loop_percent: UnitInterval = UnitInterval(Number::from(0)),
            no_joining_islands: bool = true,
            no_wormholes_to_disconnected_tiles: bool = true,
            petrification: Petrification = Petrification::None,
            poi: WorldgenFrequency = WorldgenFrequency::Never,
            portalresurection: EnabledDisabled = EnabledDisabled::None,
            prefabswaps_start: StartingSwaps = StartingSwaps::Classic,
            protected: WorldgenFrequency = WorldgenFrequency::Never,
            resettime: ResetTime,
            roads: YesNo = YesNo::Never,
            season_start: SeasonStart,
            seasonalstartingitems: YesNo,
            shadowcreatures: Frequency,
            spawnmode: SpawnMode,
            spawnprotection: AutoDetect,
            specialevent: SpecialEvent,
            spring: SeasonLength,
            start_location: QuagmireOverridesStartLocation,
            summer: SeasonLength,
            task_set: QuagmireOverridesTaskSet,
            temperaturedamage: DamageSetting,
            touchstone: WorldgenFrequency = WorldgenFrequency::Never,
            traps: WorldgenFrequency = WorldgenFrequency::Never,
            wildfires: Frequency = Frequency::Never,
            winter: SeasonLength,
            winters_feast: EventSetting,
            world_size: WorldSize = WorldSize::Small,
            year_of_the_beefalo: EventSetting,
            year_of_the_bunnyman: EventSetting,
            year_of_the_carrat: EventSetting,
            year_of_the_catcoon: EventSetting,
            year_of_the_dragonfly: EventSetting,
            year_of_the_gobbler: EventSetting,
            year_of_the_knight: EventSetting,
            year_of_the_pig: EventSetting,
            year_of_the_snake: EventSetting,
            year_of_the_varg: EventSetting,
        }
    }
}

sparse_model! {
    #[derive(Default)]
    LavaArenaOverrides {
        required {}
        optional {
            autumn: SeasonLength,
            basicresource_regrowth: EnabledDisabled = EnabledDisabled::None,
            beefaloheat: Frequency,
            boons: WorldgenFrequency = WorldgenFrequency::Never,
            brightmarecreatures: Frequency,
            crow_carnival: EventSetting,
            darkness: DamageSetting,
            day: Day,
            dropeverythingondespawn: DropEverything,
            extrastartingitems: ExtraStartingItems,
            ghostenabled: EnabledDisabled = EnabledDisabled::Always,
            ghostsanitydrain: EnabledDisabled = EnabledDisabled::Always,
            hallowed_nights: EventSetting,
            healthpenalty: EnabledDisabled = EnabledDisabled::Always,
            hunger: DamageSetting,
            keep_disconnected_tiles: bool = true,
            krampus: Frequency,
            layout_mode: LayoutMode = LayoutMode::RestrictNodesByKey,
            lessdamagetaken: DamageTaken,
            no_joining_islands: bool = true,
            no_wormholes_to_disconnected_tiles: bool = true,
            poi: WorldgenFrequency = WorldgenFrequency::Never,
            portalresurection: EnabledDisabled = EnabledDisabled::None,
            protected: WorldgenFrequency = WorldgenFrequency::Never,
            resettime: ResetTime,
            roads: YesNo = YesNo::Never,
            season_start: SeasonStart,
            seasonalstartingitems: YesNo,
            shadowcreatures: Frequency,
            spawnmode: SpawnMode,
            spawnprotection: AutoDetect,
            specialevent: SpecialEvent,
            spring: SeasonLength,
            start_location: LavaArenaOverridesStartLocation,
            summer: SeasonLength,
            task_set: LavaArenaOverridesTaskSet,
            temperaturedamage: DamageSetting,
            touchstone: WorldgenFrequency = WorldgenFrequency::Never,
            traps: WorldgenFrequency = WorldgenFrequency::Never,
            winter: SeasonLength,
            winters_feast: EventSetting,
            world_size: WorldSize = WorldSize::Small,
            year_of_the_beefalo: EventSetting,
            year_of_the_bunnyman: EventSetting,
            year_of_the_carrat: EventSetting,
            year_of_the_catcoon: EventSetting,
            year_of_the_dragonfly: EventSetting,
            year_of_the_gobbler: EventSetting,
            year_of_the_knight: EventSetting,
            year_of_the_pig: EventSetting,
            year_of_the_snake: EventSetting,
            year_of_the_varg: EventSetting,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Validate)]
#[serde(transparent)]
#[garde(transparent)]
pub struct CustomWorldOverrides(#[garde(dive)] pub BTreeMap<String, LuaScalar>);

scalar_resolve!(CustomWorldOverrides);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(tag = "kind", content = "values", deny_unknown_fields)]
pub enum WorldValues {
    #[serde(rename = "world")]
    World(#[garde(dive)] Box<WorldOverrides>),
    #[serde(rename = "forest")]
    Forest(#[garde(dive)] Box<ForestOverrides>),
    #[serde(rename = "cave")]
    Cave(#[garde(dive)] Box<CaveOverrides>),
    #[serde(rename = "quagmire")]
    Quagmire(#[garde(dive)] Box<QuagmireOverrides>),
    #[serde(rename = "lavaarena")]
    LavaArena(#[garde(dive)] Box<LavaArenaOverrides>),
    #[serde(rename = "custom")]
    Custom(#[garde(dive)] Box<CustomWorldOverrides>),
    #[serde(rename = "loaded_forest")]
    LoadedForest(#[garde(dive)] Box<LoadedForestOverrides>),
    #[serde(rename = "loaded_cave")]
    LoadedCave(#[garde(dive)] Box<LoadedCaveOverrides>),
}

impl Default for WorldValues {
    fn default() -> Self {
        Self::World(Box::default())
    }
}

impl WorldValues {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::World(_) => "world",
            Self::Forest(_) => "forest",
            Self::Cave(_) => "cave",
            Self::Quagmire(_) => "quagmire",
            Self::LavaArena(_) => "lavaarena",
            Self::Custom(_) => "custom",
            Self::LoadedForest(_) => "loaded_forest",
            Self::LoadedCave(_) => "loaded_cave",
        }
    }

    pub fn values(&self) -> Value {
        serde_json::to_value(self).expect("serializable world overrides")["values"].take()
    }
}

// Missing overrides inherit the selected native preset, including its Mod settings.
scalar_resolve!(WorldValues);

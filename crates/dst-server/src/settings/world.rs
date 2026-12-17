// Native world customization choices and defaults.

choices! {
    #[derive(Default)]
    ClusterLanguage {
        #[default] En,
        Fr,
        Es,
        Mex,
        Tr,
        De,
        It,
        Pt,
        Pl,
        Ru,
        Ko,
        Zh,
        Zht,
        Zhr,
    }

    #[derive(Default)]
    Frequency {
        Never,
        Rare,
        #[default] Default,
        Often,
        Always,
    }

    #[derive(Default)]
    WorldgenFrequency {
        Never,
        Rare,
        Uncommon,
        #[default] Default,
        Often,
        Mostly,
        Always,
        Insane,
    }

    #[derive(Default)]
    WalrusCampFrequency {
        Never,
        #[default] Default,
        Often,
        Mostly,
        Always,
        Insane,
    }

    #[derive(Default)]
    SeasonLength {
        Noseason,
        Veryshortseason,
        Shortseason,
        #[default] Default,
        Longseason,
        Verylongseason,
        Random,
    }

    #[derive(Default)]
    YesNo {
        Never,
        #[default] Default,
    }

    EnabledDisabled {
        None,
        Always,
    }

    #[derive(Default)]
    Branching {
        Never,
        Least,
        #[default] Default,
        Most,
        Random,
    }

    #[derive(Default)]
    RegrowthSpeed {
        Never,
        Veryslow,
        Slow,
        #[default] Default,
        Fast,
        Veryfast,
    }

    #[derive(Default)]
    EventSetting {
        #[default] Default,
        Enabled,
    }

    #[derive(Default)]
    DamageSetting {
        Nonlethal,
        #[default] Default,
    }

    #[derive(Default)]
    Day {
        #[default] Default,
        Longday,
        Longdusk,
        Longnight,
        Noday,
        Nodusk,
        Nonight,
        Onlyday,
        Onlydusk,
        Onlynight,
    }

    #[derive(Default)]
    DropEverything {
        #[default] Default,
        Always,
    }

    #[derive(Default)]
    ExtraStartingItems {
        #[serde(rename = "0")] Count0,
        #[serde(rename = "5")] Count5,
        #[default] Default,
        #[serde(rename = "15")] Count15,
        #[serde(rename = "20")] Count20,
        None,
    }

    LayoutMode {
        #[serde(rename = "LinkNodesByKeys")] LinkNodesByKeys,
        #[serde(rename = "RestrictNodesByKey")] RestrictNodesByKey,
    }

    #[derive(Default)]
    DamageTaken {
        Always,
        #[default] None,
        More,
    }

    #[derive(Default)]
    AutoDetect {
        Never,
        #[default] Default,
        Always,
    }

    #[derive(Default)]
    OceanWorldgenFrequency {
        #[serde(rename = "ocean_never")] Never,
        #[serde(rename = "ocean_rare")] Rare,
        #[serde(rename = "ocean_uncommon")] Uncommon,
        #[default] #[serde(rename = "ocean_default")] Default,
        #[serde(rename = "ocean_often")] Often,
        #[serde(rename = "ocean_mostly")] Mostly,
        #[serde(rename = "ocean_always")] Always,
        #[serde(rename = "ocean_insane")] Insane,
    }

    #[derive(Default)]
    Petrification {
        None,
        Few,
        #[default] Default,
        Many,
        Max,
    }

    #[derive(Default)]
    StartingSwaps {
        Classic,
        #[default] Default,
        #[serde(rename = "highly random")] HighlyRandom,
    }

    #[derive(Default)]
    ResetTime {
        None,
        Slow,
        #[default] Default,
        Fast,
        Always,
    }

    #[derive(Default)]
    SeasonStart {
        #[default] Default,
        Autumn,
        Winter,
        Spring,
        Summer,
        #[serde(rename = "autumn|spring")] AutumnSpring,
        #[serde(rename = "winter|summer")] WinterSummer,
        #[serde(rename = "autumn|winter|spring|summer")] AutumnWinterSpringSummer,
    }

    #[derive(Default)]
    SpawnMode {
        #[default] Fixed,
        Scatter,
    }

    #[derive(Default)]
    SpecialEvent {
        None,
        #[default] Default,
    }

    #[derive(Default)]
    ForestStartLocation {
        #[default] Default,
        Plus,
        Darkness,
    }

    #[derive(Default)]
    ForestTaskSet {
        #[default] Default,
        Classic,
    }

    #[derive(Default)]
    WorldSize {
        Small,
        Medium,
        #[default] Default,
        Large,
        Huge,
    }

    LoadedForestIslands {
        Always,
        Never,
        Default,
        Sometimes,
        Often,
    }

    #[derive(Default)]
    AtriumSpeed {
        Veryslow,
        Slow,
        #[default] Default,
        Fast,
        Veryfast,
    }

    #[derive(Default)]
    CaveStartLocation {
        #[default] Caves,
    }

    #[derive(Default)]
    CaveTaskSet {
        #[default] CaveDefault,
    }

    LoadedCaveRoads {
        Never,
    }

    #[derive(Default)]
    DiseaseDelay {
        None,
        Random,
        Long,
        #[default] Default,
        Short,
    }

    #[derive(Default)]
    QuagmireStartLocation {
        #[default] QuagmireStartlocation,
    }

    #[derive(Default)]
    QuagmireTaskSet {
        #[default] QuagmireTaskset,
    }

    #[derive(Default)]
    LavaArenaStartLocation {
        #[default] Lavaarena,
    }

    #[derive(Default)]
    LavaArenaTaskSet {
        #[default] LavaarenaTaskset,
    }
}

sparse_model! {
    #[derive(Default)]
    WorldOverrides {
        required {}
        optional {}
    }
}

// Keep native fields flat. Only declarations with identical defaults are shared.
macro_rules! world_overrides {
    (
        common { $($common:tt)* }
        survival { $($survival:tt)* }
        forest { $($forest:tt)* }
        cave { $($cave:tt)* }
        events { $($events:tt)* }
        quagmire { $($quagmire:tt)* }
        lavaarena { $($lavaarena:tt)* }
    ) => {
        world_model! { ForestOverrides, LoadedForestOverrides {
            $($common)* $($survival)* $($forest)*
        } loaded {
            islands: Option<LoadedForestIslands>,
        } }

        world_model! { CaveOverrides, LoadedCaveOverrides {
            $($common)* $($survival)* $($cave)*
        } loaded {
            roads: Option<LoadedCaveRoads>,
        } }

        sparse_model! { patch QuagmireOverrides {
            $($common)* $($events)* $($quagmire)*
        } }

        sparse_model! { patch LavaArenaOverrides {
            $($common)* $($events)* $($lavaarena)*
        } }
    };
}

world_overrides! {
    common {
        autumn: SeasonLength,
        basicresource_regrowth: EnabledDisabled = EnabledDisabled::None,
        beefaloheat: Frequency,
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
        krampus: Frequency,
        lessdamagetaken: DamageTaken,
        portalresurection: EnabledDisabled = EnabledDisabled::None,
        resettime: ResetTime,
        season_start: SeasonStart,
        seasonalstartingitems: YesNo,
        shadowcreatures: Frequency,
        spawnmode: SpawnMode,
        spawnprotection: AutoDetect,
        specialevent: SpecialEvent,
        spring: SeasonLength,
        summer: SeasonLength,
        temperaturedamage: DamageSetting,
        winter: SeasonLength,
        winters_feast: EventSetting,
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

    survival {
        bats_setting: Frequency,
        berrybush: WorldgenFrequency,
        boons: WorldgenFrequency,
        branching: Branching,
        bunnymen_setting: Frequency,
        chess: WorldgenFrequency,
        evergreen_regrowth: RegrowthSpeed,
        flint: WorldgenFrequency,
        fruitfly: Frequency,
        ghosts: Frequency,
        grass: WorldgenFrequency,
        grassgekkos: Frequency,
        liefs: Frequency,
        r#loop: AutoDetect,
        marshbush: WorldgenFrequency,
        merms: Frequency,
        moles_setting: Frequency,
        moon_spider: Frequency,
        mushroom: WorldgenFrequency,
        mutated_birds: YesNo,
        mutated_merm: YesNo,
        mutated_spiderqueen: YesNo,
        pigs_setting: Frequency,
        prefabswaps_start: StartingSwaps,
        rabbits_setting: Frequency,
        reeds: WorldgenFrequency,
        reeds_regrowth: RegrowthSpeed,
        regrowth: RegrowthSpeed,
        rock: WorldgenFrequency,
        sapling: WorldgenFrequency,
        spider_warriors: YesNo,
        spiderqueen: Frequency,
        spiders: WorldgenFrequency,
        spiders_setting: Frequency,
        tallbirds_setting: Frequency,
        tentacles: WorldgenFrequency,
        touchstone: WorldgenFrequency,
        trees: WorldgenFrequency,
        twiggytrees_regrowth: RegrowthSpeed,
        weather: Frequency,
        world_size: WorldSize,
    }

    forest {
        alternatehunt: Frequency,
        angrybees: WorldgenFrequency,
        antliontribute: Frequency,
        balatro: YesNo,
        bananabush_portalrate: Frequency,
        bearger: Frequency,
        beefalo: WorldgenFrequency,
        beequeen: Frequency,
        bees: WorldgenFrequency,
        bees_setting: Frequency,
        birds: Frequency,
        butterfly: Frequency,
        buzzard: WorldgenFrequency,
        buzzard_setting: Frequency,
        cactus: WorldgenFrequency,
        cactus_regrowth: RegrowthSpeed,
        carrot: WorldgenFrequency,
        carrots_regrowth: RegrowthSpeed,
        catcoon: WorldgenFrequency,
        catcoons: Frequency,
        cookiecutters: Frequency,
        crabking: Frequency,
        daywalker2: Frequency,
        deciduousmonster: Frequency,
        deciduoustree_regrowth: RegrowthSpeed,
        deerclops: Frequency,
        dragonfly: Frequency,
        eyeofterror: Frequency,
        fishschools: Frequency,
        flowers: WorldgenFrequency,
        flowers_regrowth: RegrowthSpeed,
        frograin: Frequency,
        frogs: Frequency,
        gnarwail: Frequency,
        goosemoose: Frequency,
        has_ocean: bool = true,
        hound_mounds: Frequency,
        houndmound: WorldgenFrequency,
        hounds: Frequency,
        hunt: Frequency,
        junkyard: YesNo,
        keep_disconnected_tiles: bool = true,
        klaus: Frequency,
        layout_mode: LayoutMode = LayoutMode::LinkNodesByKeys,
        lightcrab_portalrate: Frequency,
        lightning: Frequency,
        lightninggoat: WorldgenFrequency,
        lightninggoat_setting: Frequency,
        lunarhail_frequency: Frequency,
        lunarthrall_plants: Frequency,
        lureplants: Frequency,
        malbatross: Frequency,
        merm: WorldgenFrequency,
        meteorshowers: Frequency,
        meteorspawner: WorldgenFrequency,
        moles: WorldgenFrequency,
        monkeytail_portalrate: Frequency,
        moon_berrybush: WorldgenFrequency,
        moon_bullkelp: WorldgenFrequency,
        moon_carrot: WorldgenFrequency,
        moon_fissure: WorldgenFrequency,
        moon_fruitdragon: WorldgenFrequency,
        moon_hotspring: WorldgenFrequency,
        moon_rock: WorldgenFrequency,
        moon_sapling: WorldgenFrequency,
        moon_spiders: WorldgenFrequency,
        moon_starfish: WorldgenFrequency,
        moon_tree: WorldgenFrequency,
        moon_tree_regrowth: RegrowthSpeed,
        mosquitos: Frequency,
        mutated_bearger: YesNo,
        mutated_bird_gestalt: YesNo,
        mutated_buzzard_gestalt: YesNo,
        mutated_deerclops: YesNo,
        mutated_hounds: YesNo,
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
        pirateraids: Frequency,
        ponds: WorldgenFrequency,
        portal_spawnrate: Frequency,
        powder_monkey_portalrate: Frequency,
        rabbits: WorldgenFrequency,
        rifts_enabled: AutoDetect,
        rifts_frequency: Frequency,
        roads: YesNo,
        rock_ice: WorldgenFrequency,
        saltstack_regrowth: RegrowthSpeed,
        sharkboi: Frequency,
        sharks: Frequency,
        squid: Frequency,
        stageplays: YesNo,
        start_location: ForestStartLocation,
        summerhounds: YesNo,
        tallbirds: WorldgenFrequency,
        task_set: ForestTaskSet,
        terrariumchest: YesNo,
        tumbleweed: WorldgenFrequency,
        walrus: WalrusCampFrequency,
        walrus_setting: Frequency,
        wanderingtrader_enabled: EnabledDisabled = EnabledDisabled::Always,
        wasps: Frequency,
        wildfires: Frequency,
        winterhounds: YesNo,
        wobsters: Frequency,
        #[garde(length(chars, min = 1))]
        wormhole_prefab: String = "wormhole".into(),
    }

    cave {
        acidrain_enabled: EnabledDisabled = EnabledDisabled::Always,
        atriumgate: AtriumSpeed,
        banana: WorldgenFrequency,
        bat_boss: Frequency,
        bats: WorldgenFrequency,
        bunnymen: WorldgenFrequency,
        cave_ponds: WorldgenFrequency,
        cave_spiders: WorldgenFrequency,
        cave_vent_mite: Frequency,
        cavelight: RegrowthSpeed,
        chest_mimics: Frequency,
        daywalker: Frequency,
        dustmoths: Frequency,
        earthquakes: Frequency,
        fern: WorldgenFrequency,
        fissure: WorldgenFrequency,
        flower_cave: WorldgenFrequency,
        flower_cave_regrowth: RegrowthSpeed,
        gelblobs: Frequency,
        has_ocean: Option<bool>,
        ink_blights: Frequency,
        itemmimics: Frequency,
        keep_disconnected_tiles: Option<bool>,
        layout_mode: LayoutMode = LayoutMode::RestrictNodesByKey,
        lichen: WorldgenFrequency,
        lightflier_flower_regrowth: RegrowthSpeed,
        lightfliers: Frequency,
        molebats: Frequency,
        monkey: WorldgenFrequency,
        monkey_setting: Frequency,
        mushgnome: Frequency,
        mushtree: WorldgenFrequency,
        mushtree_moon_regrowth: RegrowthSpeed,
        mushtree_regrowth: RegrowthSpeed,
        nightmarecreatures: Frequency,
        no_joining_islands: Option<bool>,
        no_wormholes_to_disconnected_tiles: Option<bool>,
        rifts_enabled_cave: AutoDetect,
        rifts_frequency_cave: Frequency,
        rocky: WorldgenFrequency,
        rocky_boss: Frequency,
        rocky_setting: Frequency,
        shadowthrall_centipede: YesNo,
        shadowthrall_parasites: Frequency,
        slurper: WorldgenFrequency,
        slurtles: WorldgenFrequency,
        slurtles_setting: Frequency,
        snurtles: Frequency,
        spider_dropper: Frequency,
        spider_hider: Frequency,
        spider_spitter: Frequency,
        start_location: CaveStartLocation,
        task_set: CaveTaskSet,
        toadstool: Frequency,
        tree_rock: WorldgenFrequency,
        tree_rock_regrowth: RegrowthSpeed,
        wormattacks: Frequency,
        wormattacks_boss: Frequency,
        #[garde(length(chars, min = 1))]
        wormhole_prefab: String = "tentacle_pillar".into(),
        wormlights: WorldgenFrequency,
        worms: WorldgenFrequency,
    }

    events {
        boons: WorldgenFrequency = WorldgenFrequency::Never,
        layout_mode: LayoutMode = LayoutMode::RestrictNodesByKey,
        no_joining_islands: bool = true,
        no_wormholes_to_disconnected_tiles: bool = true,
        poi: WorldgenFrequency = WorldgenFrequency::Never,
        protected: WorldgenFrequency = WorldgenFrequency::Never,
        roads: YesNo = YesNo::Never,
        touchstone: WorldgenFrequency = WorldgenFrequency::Never,
        traps: WorldgenFrequency = WorldgenFrequency::Never,
        world_size: WorldSize = WorldSize::Small,
    }

    quagmire {
        branching: Branching = Branching::Random,
        disease_delay: DiseaseDelay = DiseaseDelay::None,
        keep_disconnected_tiles: bool,
        #[garde(dive)]
        loop_percent: UnitInterval = UnitInterval(Number::from(0)),
        petrification: Petrification = Petrification::None,
        prefabswaps_start: StartingSwaps = StartingSwaps::Classic,
        start_location: QuagmireStartLocation,
        task_set: QuagmireTaskSet,
        wildfires: Frequency = Frequency::Never,
    }

    lavaarena {
        keep_disconnected_tiles: bool = true,
        start_location: LavaArenaStartLocation,
        task_set: LavaArenaTaskSet,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Validate)]
#[serde(transparent)]
#[garde(transparent)]
pub struct CustomWorldOverrides(#[garde(dive)] pub BTreeMap<String, LuaScalar>);

scalar_resolve!(CustomWorldOverrides);

macro_rules! world_values {
    ($($variant:ident($model:ident) => $kind:literal,)+) => {
        #[derive(Clone, Debug, PartialEq, Serialize, Validate)]
        #[serde(tag = "kind", content = "values")]
        pub enum WorldValues {
            $(#[serde(rename = $kind)] $variant(#[garde(dive)] Box<$model>),)+
        }

        validation::object! {
            @deserialize
            #[serde(tag = "kind", content = "values", deny_unknown_fields)]
            enum WorldValues {
                $(#[serde(rename = $kind)] $variant(Box<$model>),)+
            }
        }

        impl WorldValues {
            pub fn kind(&self) -> &'static str {
                match self {
                    $(Self::$variant(_) => $kind,)+
                }
            }
        }
    };
}

world_values! {
    World(WorldOverrides) => "world",
    Forest(ForestOverrides) => "forest",
    Cave(CaveOverrides) => "cave",
    Quagmire(QuagmireOverrides) => "quagmire",
    LavaArena(LavaArenaOverrides) => "lavaarena",
    Custom(CustomWorldOverrides) => "custom",
    LoadedForest(LoadedForestOverrides) => "loaded_forest",
    LoadedCave(LoadedCaveOverrides) => "loaded_cave",
}

impl Default for WorldValues {
    fn default() -> Self {
        Self::World(Box::default())
    }
}

impl WorldValues {
    pub fn values(&self) -> Value {
        serde_json::to_value(self).expect("serializable world overrides")["values"].take()
    }

    fn overlay(&mut self, patch: &Self) -> Result<()> {
        match (&*self, patch) {
            (Self::Forest(base), Self::LoadedForest(_)) => {
                *self = Self::LoadedForest(Box::new(base.loaded()))
            }
            (Self::Cave(base), Self::LoadedCave(_)) => {
                *self = Self::LoadedCave(Box::new(base.loaded()))
            }
            _ => {}
        }
        match (self, patch) {
            (Self::World(_), Self::World(_)) => {}
            (Self::Forest(base), Self::Forest(patch)) => base.overlay(patch),
            (Self::Cave(base), Self::Cave(patch)) => base.overlay(patch),
            (Self::Quagmire(base), Self::Quagmire(patch)) => base.overlay(patch),
            (Self::LavaArena(base), Self::LavaArena(patch)) => base.overlay(patch),
            (Self::Custom(base), Self::Custom(patch)) => base.0.extend(patch.0.clone()),
            (Self::LoadedForest(base), Self::Forest(patch)) => base.overlay(&patch.loaded()),
            (Self::LoadedCave(base), Self::Cave(patch)) => base.overlay(&patch.loaded()),
            (Self::LoadedForest(base), Self::LoadedForest(patch)) => base.overlay(patch),
            (Self::LoadedCave(base), Self::LoadedCave(patch)) => base.overlay(patch),
            _ => bail!("cannot compose different world override kinds"),
        }
        Ok(())
    }
}

impl WorldgenOverride {
    pub(super) fn overlay(&mut self, patch: &Self) -> Result<()> {
        overlay_fields!(self, patch, enabled, worldgen_preset, settings_preset);
        if let (Some(base), Some(patch)) = (&mut self.overrides, &patch.overrides) {
            base.overlay(patch)?;
        } else if patch.overrides.is_some() {
            self.overrides.clone_from(&patch.overrides);
        }
        Ok(())
    }
}

// Missing overrides inherit the selected native preset, including its Mod settings.
scalar_resolve!(WorldValues);

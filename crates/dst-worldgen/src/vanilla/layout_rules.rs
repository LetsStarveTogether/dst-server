// Build 763928: read-only rules from map/{traps,pointsofinterest,protected_resources,boons}.lua,
// map/tasksets/{forest,caves}.lua and map/tasks/. Lua table traversal order is part of the rules.
use super::TaskSet;
use super::layouts::Area::{self, Any, Rare, Tile};

pub(super) type Pool = &'static [(Area, &'static [&'static str])];

pub(super) const TRAPS: Pool = &[
    (Tile(6), &[]),
    (Tile(7), &["Sleeping Spider"]),
    (Tile(8), &["Rotted Base"]),
    (Tile(3), &[]),
    (Tile(5), &["Beefalo Farm"]),
    (Tile(4), &[]),
    (Any, &["Fire Hounds", "Ice Hounds"]),
    (Rare, &["Dev Graveyard"]),
];

pub(super) const POINTS_OF_INTEREST: Pool = &[
    (Tile(24), &["skeleton_mushjack"]),
    (Tile(25), &["skeleton_mushjack"]),
    (Tile(7), &["skeleton_trapper", "skeleton_lumberjack"]),
    (Tile(14), &["skeleton_mushjack"]),
    (Tile(4), &["skeleton_miner_dirt"]),
    (Tile(8), &["skeleton_hunter_swamp"]),
    (
        Rare,
        &[
            "skeleton_researchlab1",
            "skeleton_researchlab3",
            "skeleton_researchlab2",
            "skeleton_dapper",
        ],
    ),
    (Tile(17), &["skeleton_lightfarmer"]),
    (Tile(5), &["skeleton_camper", "skeleton_hunter"]),
    (
        Tile(15),
        &[
            "skeleton_lumberjack",
            "skeleton_farmer",
            "skeleton_entomologist",
        ],
    ),
    (Tile(13), &["skeleton_miner", "skeleton_batfight"]),
    (Tile(3), &["skeleton_miner"]),
    (
        Tile(6),
        &["grass_spots", "skeleton_farmer", "skeleton_entomologist"],
    ),
    (
        Any,
        &[
            "skeleton_warrior",
            "skeleton_wizard_ice",
            "skeleton_wizard_fire",
            "skeleton_rain_coat",
            "skeleton_fisher",
            "skeleton_graverobber",
            "skeleton_night_hunter",
            "skeleton_construction",
            "skeleton_summer",
        ],
    ),
    (Tile(16), &["skeleton_miner"]),
];

pub(super) const PROTECTED: Pool = &[
    (Tile(24), &[]),
    (Tile(25), &[]),
    (Tile(7), &["leif_forest", "spider_forest"]),
    (Tile(14), &[]),
    (Tile(4), &["hound_rocks"]),
    (Tile(8), &["tenticle_reeds"]),
    (Rare, &[]),
    (Tile(17), &["lures_and_worms"]),
    (Tile(5), &["pigguard_grass_easy", "pigguard_grass"]),
    (Tile(15), &[]),
    (Tile(13), &[]),
    (Tile(3), &["tallbird_rocks"]),
    (
        Tile(6),
        &[
            "pigguard_berries_easy",
            "wasphive_grass_easy",
            "pigguard_berries",
        ],
    ),
    (Any, &[]),
    (Tile(16), &[]),
];

pub(super) const BOONS: Pool = &[
    (
        Any,
        &[
            "FishingBoon",
            "CookingBoon",
            "Level2GrassBoon",
            "MiscBoon",
            "Level2TwigsBoon",
            "Level2WoodBoon",
            "GrassBoon",
            "FarmingBoon",
            "WeaponBoon",
            "WoodBoon",
            "Level2RockBoon",
            "RockBoon",
            "TwigsBoon",
        ],
    ),
    (Rare, &["Level4Boon"]),
];

const FOREST_COMMON: &[&str] = &[
    "Make a pick",
    "Dig that rock",
    "Great Plains",
    "Squeltch",
    "Beeeees!",
    "Speak to the king",
    "Forest hunters",
    "Befriend the pigs",
    "For a nice walk",
    "Kill the spiders",
    "Killer bees!",
    "Make a Beehat",
    "The hunters",
    "Magic meadow",
    "Frogs and bugs",
];

const CAVE_COMMON: &[&str] = &[
    "MudWorld",
    "MudCave",
    "MudLights",
    "MudPit",
    "BigBatCave",
    "RockyLand",
    "RedForest",
    "GreenForest",
    "BlueForest",
    "SpillagmiteCaverns",
    "SwampySinkhole",
    "CaveSwamp",
    "UndergroundForest",
    "PleasantSinkhole",
    "FungalNoiseForest",
    "FungalNoiseMeadow",
    "BatCloister",
    "RabbitTown",
    "RabbitCity",
    "SpiderLand",
    "RabbitSpiderWar",
    "CentipedeCaveTask",
];

pub(super) type FixedPiece = (&'static str, usize, &'static [&'static str]);

pub(super) fn fixed(task_set: TaskSet) -> &'static [FixedPiece] {
    match task_set {
        TaskSet::Forest => &[
            ("MoonAltarRockGlass", 1, &["MoonIsland_Mine"]),
            ("BathbombedHotspring", 1, &["MoonIsland_Baths"]),
            ("MoonAltarRockIdol", 1, &["MoonIsland_Mine"]),
            (
                "WormholeGrass",
                8,
                &[
                    "Make a pick",
                    "Dig that rock",
                    "Great Plains",
                    "Squeltch",
                    "Beeeees!",
                    "Speak to the king",
                    "Forest hunters",
                    "Befriend the pigs",
                    "For a nice walk",
                    "Kill the spiders",
                    "Killer bees!",
                    "Make a Beehat",
                    "The hunters",
                    "Magic meadow",
                    "Frogs and bugs",
                    "Badlands",
                ],
            ),
            ("MoonAltarRockSeed", 1, &["MoonIsland_Mine"]),
            (
                "MooseNest",
                9,
                &[
                    "Make a pick",
                    "Beeeees!",
                    "Speak to the king",
                    "Forest hunters",
                    "Befriend the pigs",
                    "For a nice walk",
                    "Make a Beehat",
                    "Magic meadow",
                    "Frogs and bugs",
                ],
            ),
            (
                "ResurrectionStone",
                2,
                &[
                    "Make a pick",
                    "Dig that rock",
                    "Great Plains",
                    "Squeltch",
                    "Beeeees!",
                    "Speak to the king",
                    "Forest hunters",
                    "Badlands",
                ],
            ),
            (
                "MoonFissures",
                1,
                &[
                    "MoonIsland_Fissures",
                    "MoonIsland_Mine",
                    "MoonIsland_Forest",
                ],
            ),
            ("CaveEntrance", 10, FOREST_COMMON),
        ],
        TaskSet::ClassicForest => &[
            (
                "ResurrectionStone",
                2,
                &[
                    "Make a pick",
                    "Dig that rock",
                    "Great Plains",
                    "Squeltch",
                    "Beeeees!",
                    "Speak to the king",
                    "Forest hunters",
                ],
            ),
            ("WormholeGrass", 8, FOREST_COMMON),
            (
                "CaveEntrance",
                10,
                &[
                    "Make a pick",
                    "Dig that rock",
                    "Great Plains",
                    "Squeltch",
                    "Beeeees!",
                    "Speak to the king classic",
                    "Forest hunters",
                    "Befriend the pigs",
                    "For a nice walk",
                    "Kill the spiders",
                    "Killer bees!",
                    "Make a Beehat",
                    "The hunters",
                    "Magic meadow",
                    "Frogs and bugs",
                ],
            ),
        ],
        TaskSet::Cave => &[
            ("ResurrectionStone", 2, CAVE_COMMON),
            ("TentaclePillar", 10, CAVE_COMMON),
            (
                "TentaclePillarToAtrium",
                1,
                &["BigBatCave", "GreenForest", "CentipedeCaveTask"],
            ),
            ("skeleton_notplayer", 1, CAVE_COMMON),
        ],
    }
}

// None marks tasks with level_set_piece_blocker. Tile 0 matches no layout pool.
pub(super) fn background(task: &str) -> Option<u16> {
    match task {
        "Badlands" | "Lightning Bluff" => Some(4),
        "BatCloister" | "BigBatCave" | "RockyLand" | "ToadStoolTask2" => Some(13),
        "Beeeees!" | "Frogs and bugs" | "Killer bees!" | "Make a Beehat" | "Make a pick"
        | "MooseBreedingTask" | "Speak to the king" => Some(6),
        "Befriend the pigs"
        | "For a nice walk"
        | "Forest hunters"
        | "Magic meadow"
        | "Speak to the king classic" => Some(7),
        "BlueForest" | "FungalNoiseForest" | "FungalNoiseMeadow" => Some(14),
        "CaveExitTask1" | "CaveExitTask10" | "CaveExitTask2" | "CaveExitTask3"
        | "CaveExitTask4" | "CaveExitTask5" | "CaveExitTask6" | "CaveExitTask7"
        | "CaveExitTask8" | "CaveExitTask9" | "PleasantSinkhole" | "RabbitCity"
        | "RabbitSpiderWar" | "RabbitTown" | "SpiderLand" | "UndergroundForest" => Some(15),
        "CaveJungle" | "LichenLand" | "MudCave" | "MudLights" | "MudPit" | "MudWorld"
        | "ToadStoolTask1" | "ToadStoolTask3" => Some(17),
        "Dig that rock" | "Kill the spiders" | "Mole Colony Rocks" => Some(3),
        "Great Plains" | "The hunters" => Some(5),
        "GreenForest" => Some(25),
        "MoonIsland_Baths"
        | "MoonIsland_Beach"
        | "MoonIsland_Forest"
        | "MoonIsland_IslandShards"
        | "MoonIsland_Mine" => None,
        "RedForest" => Some(24),
        "SpillagmiteCaverns" => Some(16),
        "Squeltch" => Some(8),
        _ => Some(0),
    }
}

// SURVIVAL_TOGETHER and SURVIVAL_TOGETHER_CLASSIC share this list in map/levels/forest.lua.
pub(super) const REQUIRED: &[&str] = &["Sculptures_1", "Maxwell5"];
pub(super) const RANDOM_COUNT: usize = 4;
pub(super) const RANDOM: &[&str] = &[
    "Sculptures_2",
    "Sculptures_3",
    "Sculptures_4",
    "Sculptures_5",
    "Chessy_1",
    "Chessy_2",
    "Chessy_3",
    "Chessy_4",
    "Chessy_5",
    "Chessy_6",
    "Maxwell1",
    "Maxwell2",
    "Maxwell3",
    "Maxwell4",
    "Maxwell6",
    "Maxwell7",
    "Warzone_1",
    "Warzone_2",
    "Warzone_3",
];

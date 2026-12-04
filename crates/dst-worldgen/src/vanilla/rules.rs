// Ordered inputs from build 763928, scripts/map/tasksets/{forest,caves}.lua.
use super::TaskSet;

const FOREST_TASKS: &[&str] = &[
    "Make a pick",
    "Dig that rock",
    "Great Plains",
    "Squeltch",
    "Beeeees!",
    "Speak to the king",
    "Forest hunters",
    "Badlands",
    "For a nice walk",
    "Lightning Bluff",
    "MoonIsland_IslandShards",
    "MoonIsland_Beach",
    "MoonIsland_Forest",
    "MoonIsland_Baths",
    "MoonIsland_Mine",
];

const FOREST_OPTIONAL: &[&str] = &[
    "Befriend the pigs",
    "Kill the spiders",
    "Killer bees!",
    "Make a Beehat",
    "The hunters",
    "Magic meadow",
    "Frogs and bugs",
    "Mole Colony Deciduous",
    "Mole Colony Rocks",
    "MooseBreedingTask",
];

const CLASSIC_TASKS: &[&str] = &[
    "Make a pick",
    "Dig that rock",
    "Great Plains",
    "Squeltch",
    "Beeeees!",
    "Speak to the king classic",
    "Forest hunters",
    "For a nice walk",
];

const CLASSIC_OPTIONAL: &[&str] = &[
    "Befriend the pigs",
    "Kill the spiders",
    "Killer bees!",
    "Make a Beehat",
    "The hunters",
    "Magic meadow",
    "Frogs and bugs",
];

const CAVE_TASKS: &[&str] = &[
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
    "MoonCaveForest",
    "ArchiveMaze",
    "CaveExitTask1",
    "CaveExitTask2",
    "CaveExitTask3",
    "CaveExitTask4",
    "CaveExitTask5",
    "CaveExitTask6",
    "CaveExitTask7",
    "CaveExitTask8",
    "CaveExitTask9",
    "CaveExitTask10",
    "CentipedeCaveTask",
    "ToadStoolTask1",
    "ToadStoolTask2",
    "ToadStoolTask3",
    "LichenLand",
    "Residential",
    "Military",
    "Sacred",
    "TheLabyrinth",
    "SacredAltar",
    "AtriumMaze",
];

const CAVE_OPTIONAL: &[&str] = &[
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
    "MoreAltars",
    "CaveJungle",
    "SacredDanger",
    "MilitaryPits",
    "MuddySacred",
    "Residential2",
    "Residential3",
];

pub(super) fn task_lists(
    set: TaskSet,
) -> (&'static [&'static str], &'static [&'static str], usize) {
    match set {
        TaskSet::Forest => (FOREST_TASKS, FOREST_OPTIONAL, 5),
        TaskSet::ClassicForest => (CLASSIC_TASKS, CLASSIC_OPTIONAL, 4),
        TaskSet::Cave => (CAVE_TASKS, CAVE_OPTIONAL, 8),
    }
}

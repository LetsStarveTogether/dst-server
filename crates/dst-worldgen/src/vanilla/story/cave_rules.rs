// Build 763928: default cave task set, map/tasks/{caves,ruins}.lua and map/rooms/cave.
// Room choices preserve the Lua table order after Level:EnqueueATask copies each task.
use super::background::RoomTemplate;
use super::lock_rules::Rule;
use super::rooms::RoomCount::{self, Fixed, Range};

pub(super) fn rooms(task: &str) -> Option<&'static [(&'static str, RoomCount)]> {
    Some(match task {
        "ArchiveMaze" => &[("ArchiveMazeRooms", Fixed(4))],
        "AtriumMaze" => &[("AtriumMazeRooms", Fixed(8))],
        "BatCloister" => &[("PitRoom", Fixed(2))],
        "BigBatCave" => &[
            ("FernyBatCave", Fixed(2)),
            ("BatCave", Fixed(3)),
            ("PitRoom", Fixed(4)),
            ("BattyCave", Fixed(1)),
        ],
        "BlueForest" => &[
            ("BlueMushForest", Fixed(1)),
            ("BlueMushMeadow", Fixed(2)),
            ("BlueSpiderForest", Fixed(1)),
            ("DropperDesolation", Fixed(1)),
        ],
        "CaveExitTask1" => &[("CaveExitRoom", Fixed(1)), ("RabbitArea", Fixed(1))],
        "CaveExitTask10" => &[("GreenMushRabbits", Fixed(1)), ("CaveExitRoom", Fixed(1))],
        "CaveExitTask2" => &[("CaveExitRoom", Fixed(1)), ("RabbitTown", Fixed(1))],
        "CaveExitTask3" => &[("RabbitSinkhole", Fixed(1)), ("CaveExitRoom", Fixed(1))],
        "CaveExitTask4" => &[("CaveExitRoom", Fixed(1)), ("SpiderIncursion", Fixed(1))],
        "CaveExitTask5" => &[("SinkholeForest", Fixed(1)), ("CaveExitRoom", Fixed(1))],
        "CaveExitTask6" => &[("SinkholeCopses", Fixed(1)), ("CaveExitRoom", Fixed(1))],
        "CaveExitTask7" => &[("CaveExitRoom", Fixed(1)), ("SinkholeOasis", Fixed(1))],
        "CaveExitTask8" => &[("CaveExitRoom", Fixed(1)), ("GrasslandSinkhole", Fixed(1))],
        "CaveExitTask9" => &[("GreenMushSinkhole", Fixed(1)), ("CaveExitRoom", Fixed(1))],
        "CaveJungle" => &[
            ("CaveJungle", Range(1, 2)),
            ("LichenMeadow", Fixed(1)),
            ("MonkeyMeadow", Range(1, 2)),
            ("WetWilds", Range(1, 2)),
            ("PitRoom", Fixed(2)),
        ],
        "CaveSwamp" => &[
            ("DarkSwamp", Fixed(2)),
            ("PitRoom", Fixed(2)),
            ("TentacleMud", Fixed(1)),
        ],
        "CentipedeCaveTask" => &[
            ("VentsRoom", Range(3, 2)),
            ("RockTreeRoom", Range(2, 2)),
            ("CentipedeNest", Fixed(1)),
            ("VentsRoom_exit", Fixed(3)),
        ],
        "FungalNoiseForest" => &[
            ("RedMushForest", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("FungusNoiseForest", Fixed(3)),
            ("GreenMushForest", Fixed(1)),
            ("BlueMushForest", Fixed(1)),
        ],
        "FungalNoiseMeadow" => &[
            ("PitRoom", Fixed(2)),
            ("FungusNoiseMeadow", Fixed(3)),
            ("GreenMushMeadow", Fixed(1)),
            ("SpillagmiteMeadow", Fixed(1)),
            ("BlueMushMeadow", Fixed(1)),
        ],
        "GreenForest" => &[
            ("GreenMushForest", Fixed(2)),
            ("GreenMushSinkhole", Fixed(1)),
            ("GreenMushPonds", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("GreenMushMeadow", Fixed(1)),
            ("GreenMushRabbits", Fixed(1)),
            ("GreenMushNoise", Fixed(1)),
        ],
        "LichenLand" => &[
            ("WetWilds", Range(1, 2)),
            ("LichenLand", Fixed(3)),
            ("PitRoom", Fixed(2)),
            ("LichenMeadow", Range(1, 2)),
        ],
        "Military" => &[("MilitaryMaze", Fixed(4)), ("Barracks", Fixed(1))],
        "MilitaryPits" => &[("MilitaryMaze", Fixed(3)), ("Barracks", Fixed(3))],
        "MoonCaveForest" => &[
            ("MoonMushForest", Fixed(3)),
            ("MoonMushForest_entrance", Fixed(1)),
        ],
        "MoreAltars" => &[("PitRoom", Fixed(2)), ("BrokenAltar", Fixed(1))],
        "MudCave" => &[
            ("WormPlantField", Fixed(1)),
            ("SlurtlePlains", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("MudWithRabbit", Fixed(1)),
        ],
        "MudLights" => &[
            ("LightPlantField", Fixed(3)),
            ("WormPlantField", Fixed(1)),
            ("PitRoom", Fixed(2)),
        ],
        "MudPit" => &[("PitRoom", Fixed(4)), ("SlurtlePlains", Fixed(1))],
        "MudWorld" => &[
            ("PitRoom", Fixed(2)),
            ("WormPlantField", Fixed(1)),
            ("LightPlantField", Fixed(2)),
            ("SlurtlePlains", Fixed(1)),
            ("FernGully", Fixed(1)),
            ("MudWithRabbit", Fixed(1)),
        ],
        "MuddySacred" => &[
            ("Spiral", Range(0, 2)),
            ("SacredBarracks", Range(0, 2)),
            ("MonkeyMeadow", Fixed(1)),
            ("BrokenAltar", Range(0, 2)),
            ("WetWilds", Fixed(1)),
            ("Bishops", Range(0, 2)),
        ],
        "PleasantSinkhole" => &[
            ("SparseSinkholes", Fixed(1)),
            ("GrasslandSinkhole", Fixed(3)),
            ("PitRoom", Fixed(2)),
            ("SinkholeOasis", Fixed(1)),
        ],
        "RabbitCity" => &[
            ("RabbitCity", Fixed(1)),
            ("RabbitArea", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("RabbitTown", Fixed(2)),
        ],
        "RabbitSpiderWar" => &[
            ("RabbitArea", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("SpiderIncursion", Fixed(1)),
        ],
        "RabbitTown" => &[
            ("RabbitSinkhole", Fixed(1)),
            ("RabbitArea", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("RabbitTown", Fixed(1)),
        ],
        "RedForest" => &[
            ("RedMushPillars", Fixed(1)),
            ("RedMushForest", Fixed(2)),
            ("PitRoom", Fixed(2)),
            ("StalagmiteForest", Fixed(1)),
            ("SpillagmiteMeadow", Fixed(1)),
            ("RedSpiderForest", Fixed(1)),
        ],
        "Residential" => &[("Vacant", Fixed(3)), ("PitRoom", Fixed(2))],
        "Residential2" => &[
            ("Vacant", Fixed(1)),
            ("CaveJungle", Fixed(1)),
            ("RuinedCity", Fixed(2)),
        ],
        "Residential3" => &[("Vacant", Range(3, 2))],
        "RockyLand" => &[
            ("BatsAndRocky", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("BatsAndSlurtles", Fixed(1)),
            ("SlurtleCanyon", Fixed(1)),
            ("RockyPlains", Fixed(2)),
            ("RockyHatchingGrounds", Fixed(1)),
        ],
        "Sacred" => &[
            ("Spiral", Range(1, 2)),
            ("PitRoom", Fixed(2)),
            ("SacredBarracks", Range(1, 2)),
            ("BrokenAltar", Range(1, 2)),
            ("Bishops", Range(1, 2)),
        ],
        "SacredAltar" => &[("Altar", Fixed(1)), ("PitRoom", Fixed(2))],
        "SacredDanger" => &[("Barracks", Range(1, 2)), ("SacredBarracks", Range(1, 2))],
        "SpiderLand" => &[
            ("PitRoom", Fixed(2)),
            ("SpiderSinkholeMarsh", Fixed(1)),
            ("SpidersAndBats", Fixed(1)),
            ("SpiderIncursion", Fixed(1)),
        ],
        "SpillagmiteCaverns" => &[
            ("StalagmitesAndLights", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("ThuleciteDebris", Fixed(1)),
            ("SpillagmiteForest", Fixed(1)),
            ("DropperCanyon", Fixed(1)),
            ("SpidersAndBats", Fixed(1)),
        ],
        "SwampySinkhole" => &[
            ("TentaclesAndTrees", Fixed(1)),
            ("TentacleMud", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("SinkholeSwamp", Fixed(1)),
        ],
        "TheLabyrinth" => &[("Labyrinth", Range(5, 2)), ("RuinedGuarden", Fixed(1))],
        "ToadStoolTask1" | "ToadStoolTask3" => &[
            ("ToadstoolArenaMud", Fixed(1)),
            ("ToadstoolArenaBGMud", Fixed(2)),
        ],
        "ToadStoolTask2" => &[
            ("ToadstoolArenaBGCave", Fixed(2)),
            ("ToadstoolArenaCave", Fixed(1)),
        ],
        "UndergroundForest" => &[
            ("SinkholeForest", Fixed(3)),
            ("SparseSinkholes", Fixed(1)),
            ("PitRoom", Fixed(2)),
            ("SinkholeCopses", Fixed(1)),
        ],
        _ => return None,
    })
}

pub(super) fn locks(task: &str) -> Option<Rule> {
    Some(match task {
        "ArchiveMaze" => Rule {
            locks: &[&[60]],
            grants: &[],
        },
        "AtriumMaze" => Rule {
            locks: &[&[32, 33], &[41]],
            grants: &[],
        },
        "BatCloister" => Rule {
            locks: &[&[38], &[32, 33]],
            grants: &[38, 33],
        },
        "BigBatCave" => Rule {
            locks: &[&[38], &[31, 32]],
            grants: &[38, 32, 52],
        },
        "BlueForest" => Rule {
            locks: &[&[38], &[31, 32]],
            grants: &[32, 59, 44],
        },
        "CaveExitTask1" | "CaveExitTask2" | "CaveExitTask3" | "CaveExitTask4" => Rule {
            locks: &[&[44]],
            grants: &[],
        },
        "CaveExitTask10" | "CaveExitTask5" | "CaveExitTask6" | "CaveExitTask7"
        | "CaveExitTask8" | "CaveExitTask9" => Rule {
            locks: &[&[45]],
            grants: &[],
        },
        "CaveJungle" | "Residential" => Rule {
            locks: &[&[31, 32], &[41]],
            grants: &[32, 41],
        },
        "CaveSwamp" | "SwampySinkhole" => Rule {
            locks: &[&[38], &[32, 33]],
            grants: &[38],
        },
        "CentipedeCaveTask" => Rule {
            locks: &[&[38], &[33, 34]],
            grants: &[38, 34, 61],
        },
        "FungalNoiseForest" => Rule {
            locks: &[&[38], &[32, 33]],
            grants: &[38, 33, 45],
        },
        "FungalNoiseMeadow" => Rule {
            locks: &[&[38], &[32, 33], &[52]],
            grants: &[38, 33, 45],
        },
        "GreenForest" => Rule {
            locks: &[&[38], &[31, 32]],
            grants: &[38, 32, 58, 44],
        },
        "LichenLand" => Rule {
            locks: &[&[30, 31]],
            grants: &[31, 41],
        },
        "Military" | "MilitaryPits" => Rule {
            locks: &[&[32, 33], &[41]],
            grants: &[33, 41],
        },
        "MoonCaveForest" => Rule {
            locks: &[&[59]],
            grants: &[60],
        },
        "MoreAltars" | "SacredDanger" => Rule {
            locks: &[&[42], &[41], &[33, 34, 35]],
            grants: &[42, 41],
        },
        "MudCave" | "MudLights" | "MudPit" => Rule {
            locks: &[&[38], &[30, 31]],
            grants: &[38, 31],
        },
        "MudWorld" => Rule {
            locks: &[&[]],
            grants: &[38, 30],
        },
        "MuddySacred" => Rule {
            locks: &[&[42], &[41], &[33, 34, 35]],
            grants: &[42, 41, 33],
        },
        "PleasantSinkhole" | "UndergroundForest" => Rule {
            locks: &[&[38], &[32, 33]],
            grants: &[38, 51, 33, 45],
        },
        "RabbitCity" | "RabbitTown" => Rule {
            locks: &[&[38], &[32, 33]],
            grants: &[38, 47, 33, 45],
        },
        "RabbitSpiderWar" => Rule {
            locks: &[&[38], &[32, 33]],
            grants: &[38, 23, 47, 33],
        },
        "RedForest" => Rule {
            locks: &[&[38], &[31, 32]],
            grants: &[38, 32, 57, 44],
        },
        "Residential2" | "Residential3" => Rule {
            locks: &[&[41]],
            grants: &[41],
        },
        "RockyLand" | "SpillagmiteCaverns" => Rule {
            locks: &[&[38], &[31, 32]],
            grants: &[38, 32],
        },
        "Sacred" => Rule {
            locks: &[&[32, 33], &[41]],
            grants: &[33, 41, 42],
        },
        "SacredAltar" | "TheLabyrinth" => Rule {
            locks: &[&[33, 34], &[41]],
            grants: &[34, 41, 42],
        },
        "SpiderLand" => Rule {
            locks: &[&[38], &[32, 33]],
            grants: &[38, 23, 33],
        },
        "ToadStoolTask1" => Rule {
            locks: &[&[38], &[31, 32]],
            grants: &[],
        },
        "ToadStoolTask2" | "ToadStoolTask3" => Rule {
            locks: &[&[38], &[32, 33]],
            grants: &[],
        },
        _ => return None,
    })
}

pub(super) fn background(task: &str) -> Option<&'static str> {
    Some(match task {
        "ArchiveMaze" => "ArchiveMazeRooms",
        "AtriumMaze" => "AtriumMazeRooms",
        "BatCloister" => "BatCave",
        "BigBatCave" | "MudCave" => "BGBatCaveRoom",
        "BlueForest" => "BGBlueMush",
        "CaveExitTask1" | "CaveExitTask10" | "CaveExitTask2" | "CaveExitTask3"
        | "CaveExitTask4" | "CaveExitTask5" | "CaveExitTask6" | "CaveExitTask7"
        | "CaveExitTask8" | "CaveExitTask9" | "PleasantSinkhole" | "RabbitCity" | "RabbitTown"
        | "UndergroundForest" => "BGSinkhole",
        "CaveJungle" | "MuddySacred" => "BGWildsRoom",
        "CaveSwamp" => "BGSinkholeSwamp",
        "CentipedeCaveTask" => "BGVentsRoom",
        "FungalNoiseForest" | "FungalNoiseMeadow" => "FungusNoiseMeadow",
        "GreenForest" => "BGGreenMush",
        "LichenLand" | "Residential2" | "Residential3" => "BGWilds",
        "Military" | "MilitaryPits" => "MilitaryMaze",
        "MoonCaveForest" => "MoonMushForest",
        "MoreAltars" | "Sacred" | "SacredAltar" | "ToadStoolTask1" | "ToadStoolTask2"
        | "ToadStoolTask3" => "Blank",
        "MudLights" => "WormPlantField",
        "MudPit" => "FernGully",
        "MudWorld" => "BGMud",
        "RabbitSpiderWar" => "SparseSinkholes",
        "RedForest" => "BGRedMush",
        "Residential" => "RuinedCity",
        "RockyLand" => "BGRockyCaveRoom",
        "SacredDanger" => "BGSacred",
        "SpiderLand" => "PitRoom",
        "SpillagmiteCaverns" => "BGSpillagmiteRoom",
        "SwampySinkhole" => "BGSinkholeSwampRoom",
        "TheLabyrinth" => "Labyrinth",
        _ => return None,
    })
}

pub(super) fn site(template: &str) -> Option<RoomTemplate> {
    let (tile, kind, connection, colour) = match template {
        "Altar" | "Bishops" | "BrokenAltar" | "SacredBarracks" | "Spiral" => {
            (1, 0, 1, [0.3, 0.2, 0.1, 0.3])
        }
        "ArchiveMazeEntrance" | "MoonMushForest" => (46, 0, 1, [0.1, 0.1, 0.8, 0.9]),
        "ArchiveMazeRooms" | "AtriumMazeRooms" => (200, 0, 0, [0.3, 0.2, 0.1, 0.3]),
        "AtriumMazeEntrance" | "LabyrinthEntrance" | "RuinedCityEntrance" => {
            (17, 0, 1, [0.2, 0.0, 0.2, 0.3])
        }
        "BGBatCaveRoom" | "BatCave" | "BattyCave" | "FernyBatCave" => {
            (13, 5, 1, [0.3, 0.2, 0.1, 0.3])
        }
        "BGBlueMush" | "BlueMushForest" | "BlueMushMeadow" | "BlueSpiderForest"
        | "DropperDesolation" => (14, 0, 1, [0.1, 0.1, 0.8, 0.9]),
        "BGGreenMush" | "GreenMushForest" => (25, 0, 1, [0.1, 0.8, 0.1, 0.9]),
        "BGMud" | "FernGully" | "LightPlantField" | "MudWithRabbit" | "SlurtlePlains"
        | "WormPlantField" => (17, 0, 1, [0.7, 0.5, 0.3, 0.9]),
        "BGRedMush" | "RedMushForest" | "SpillagmiteMeadow" | "StalagmiteForest" => {
            (24, 0, 1, [0.8, 0.1, 0.1, 0.9])
        }
        "BGRockyCaveRoom"
        | "BatsAndRocky"
        | "BatsAndSlurtles"
        | "RockyHatchingGrounds"
        | "RockyPlains"
        | "SlurtleCanyon" => (126, 5, 1, [0.7, 0.7, 0.7, 0.9]),
        "BGSacred" => (18, 0, 1, [0.3, 0.2, 0.1, 0.3]),
        "BGSinkhole" => (15, 5, 1, [0.1, 0.8, 0.2, 0.9]),
        "BGSinkholeSwamp"
        | "BGSinkholeSwampRoom"
        | "DarkSwamp"
        | "SinkholeSwamp"
        | "TentacleMud"
        | "TentaclesAndTrees" => (8, 5, 1, [0.4, 0.1, 0.6, 0.9]),
        "BGSpillagmiteRoom"
        | "DropperCanyon"
        | "SpidersAndBats"
        | "SpillagmiteForest"
        | "StalagmitesAndLights"
        | "ThuleciteDebris" => (16, 5, 1, [0.4, 0.4, 0.4, 0.9]),
        "BGVentsRoom" => (260, 2, 1, [0.8, 1.0, 0.8, 0.5]),
        "BGWilds"
        | "CaveJungle"
        | "LichenLand"
        | "LichenMeadow"
        | "MonkeyMeadow"
        | "ToadstoolArenaBGMud"
        | "Vacant"
        | "WetWilds" => (17, 0, 1, [0.3, 0.2, 0.1, 0.3]),
        "BGWildsRoom" | "RuinedGuarden" => (17, 5, 1, [0.3, 0.2, 0.1, 0.3]),
        "Barracks" | "ToadstoolArenaBGCave" => (13, 0, 1, [0.3, 0.2, 0.1, 0.3]),
        "BridgeEntrance" => (1, 0, 1, [0.0, 0.2, 0.2, 0.3]),
        "CaveExitRoom" => (15, 0, 1, [0.25, 0.28, 0.25, 0.5]),
        "CentipedeNest" | "RockTreeRoom" => (260, 5, 1, [0.8, 1.0, 0.8, 0.5]),
        "FungusNoiseForest" | "FungusNoiseMeadow" => (127, 5, 1, [1.0, 1.0, 1.0, 0.9]),
        "GrasslandSinkhole" | "SinkholeOasis" | "SparseSinkholes" => {
            (15, 0, 1, [0.1, 0.8, 0.2, 0.9])
        }
        "GreenMushMeadow" | "GreenMushPonds" | "GreenMushRabbits" | "GreenMushSinkhole" => {
            (25, 0, 1, [0.1, 0.8, 0.3, 0.9])
        }
        "GreenMushNoise" => (25, 0, 1, [0.36, 0.32, 0.38, 0.5]),
        "Labyrinth" => (18, 0, 1, [0.25, 0.28, 0.25, 0.5]),
        "MilitaryEntrance" => (16, 0, 1, [0.2, 0.0, 0.2, 0.3]),
        "MilitaryMaze" => (1, 0, 0, [0.3, 0.2, 0.1, 0.3]),
        "MoonMushForest_entrance" => (120, 0, 1, [0.1, 0.1, 0.8, 0.9]),
        "PitRoom" => (1, 5, 0, [0.25, 0.28, 0.25, 0.5]),
        "RabbitArea" => (15, 5, 1, [0.3, 0.2, 0.1, 0.3]),
        "RabbitCity" => (15, 0, 1, [0.3, 0.2, 0.5, 0.9]),
        "RabbitSinkhole" => (15, 5, 1, [0.15, 0.18, 0.15, 0.5]),
        "RabbitTown" => (15, 0, 1, [0.3, 0.2, 0.3, 0.9]),
        "RedMushPillars" | "RedSpiderForest" => (24, 0, 1, [0.8, 0.1, 0.4, 0.9]),
        "RuinedCity" => (17, 0, 0, [0.25, 0.28, 0.25, 0.5]),
        "SinkholeCopses" | "SinkholeForest" => (15, 0, 1, [0.2, 1.0, 0.5, 0.9]),
        "SpiderIncursion" => (15, 5, 1, [0.1, 0.08, 0.05, 0.5]),
        "SpiderSinkholeMarsh" => (8, 0, 1, [0.45, 0.75, 0.45, 0.5]),
        "ToadstoolArenaCave" => (13, 0, 1, [1.0, 0.0, 0.0, 0.9]),
        "ToadstoolArenaMud" => (17, 0, 1, [1.0, 0.0, 0.0, 0.9]),
        "VentsRoom" => (260, 0, 1, [0.8, 1.0, 0.8, 0.5]),
        "VentsRoom_exit" => (8449, 0, 1, [0.1, 0.1, 0.8, 0.9]),
        _ => return None,
    };
    Some(RoomTemplate {
        tile,
        kind,
        connection,
        colour,
    })
}

pub(super) fn template_tags(name: &str) -> &'static [&'static str] {
    match name {
        "Altar" | "BGSacred" | "Barracks" | "Bishops" | "BrokenAltar" | "Labyrinth"
        | "MilitaryMaze" | "RuinedCity" | "RuinedGuarden" | "SacredBarracks" | "Spiral"
        | "Vacant" => &["Nightmare"],
        "ArchiveMazeEntrance" => &["RoadPoison", "lunacyarea"],
        "ArchiveMazeRooms" | "AtriumMazeRooms" => &["ForceDisconnected", "RoadPoison"],
        "AtriumMazeEntrance" => &["RoadPoison"],
        "BGVentsRoom" | "CentipedeNest" | "RockTreeRoom" | "VentsRoom" => &["fumarolearea"],
        "BridgeEntrance" => &["ForceConnected", "RoadPoison", "Nightmare"],
        "LabyrinthEntrance" | "MilitaryEntrance" | "RuinedCityEntrance" => {
            &["ForceConnected", "Nightmare"]
        }
        "MoonMushForest_entrance" => &["GrottoWarEntrance"],
        "VentsRoom_exit" => &["ExitPiece", "fumarolearea"],
        _ => &[],
    }
}

pub(super) fn task_tags(name: &str) -> &'static [&'static str] {
    match name {
        "ArchiveMaze" => &["nocavein"],
        "AtriumMaze" => &["Atrium", "Nightmare"],
        "CaveJungle" | "LichenLand" | "Military" | "MilitaryPits" | "MoreAltars"
        | "MuddySacred" | "Residential" | "Residential2" | "Residential3" | "Sacred"
        | "SacredAltar" | "SacredDanger" | "TheLabyrinth" => &["Nightmare"],
        "MoonCaveForest" => &["lunacyarea", "MushGnomeSpawnArea"],
        _ => &[],
    }
}

pub(super) fn colour(task: &str) -> Option<[f64; 4]> {
    Some(match task {
        "CaveJungle" | "LichenLand" => [0.0, 0.0, 0.0, 1.0],
        "UndergroundForest" => [0.0, 0.3, 0.0, 0.9],
        "PleasantSinkhole" => [0.0, 0.5, 0.0, 0.9],
        "FungalNoiseMeadow" => [0.0, 0.5, 0.8, 0.9],
        "FungalNoiseForest" => [0.0, 0.5, 1.0, 0.9],
        "Residential" => [0.2, 0.2, 0.0, 1.0],
        "SpiderLand" => [0.2, 0.5, 0.2, 0.9],
        "MoonCaveForest" | "SpillagmiteCaverns" => [0.3, 0.3, 0.3, 0.9],
        "TheLabyrinth" => [0.4, 0.4, 0.0, 1.0],
        "RockyLand" => [0.5, 0.5, 0.5, 0.9],
        "BlueForest" => [0.5, 0.5, 1.0, 0.9],
        "GreenForest" => [0.5, 1.0, 0.5, 0.9],
        "SwampySinkhole" => [0.6, 0.1, 0.7, 0.9],
        "RabbitSpiderWar" => [0.6, 0.2, 0.0, 0.9],
        "SacredAltar" => [0.6, 0.3, 0.0, 1.0],
        "MudPit" | "MudWorld" => [0.6, 0.4, 0.0, 0.9],
        "AtriumMaze" | "Military" | "MilitaryPits" | "Sacred" => [0.6, 0.6, 0.0, 1.0],
        "CaveSwamp" => [0.7, 0.1, 0.6, 0.9],
        "MudCave" | "MudLights" => [0.7, 0.5, 0.0, 0.9],
        "BatCloister" => [0.7, 0.7, 0.7, 0.9],
        "BigBatCave" | "CentipedeCaveTask" => [0.8, 0.8, 0.8, 0.9],
        "ToadStoolTask1" | "ToadStoolTask2" | "ToadStoolTask3" => [1.0, 0.0, 0.0, 0.9],
        "ArchiveMaze" => [1.0, 0.0, 0.0, 1.0],
        "MoreAltars" | "MuddySacred" | "Residential2" | "Residential3" | "SacredDanger" => {
            [1.0, 0.0, 0.6, 1.0]
        }
        "CaveExitTask1" | "CaveExitTask10" | "CaveExitTask2" | "CaveExitTask3"
        | "CaveExitTask4" | "CaveExitTask5" | "CaveExitTask6" | "CaveExitTask7"
        | "CaveExitTask8" | "CaveExitTask9" => [1.0, 0.0, 1.0, 1.0],
        "RedForest" => [1.0, 0.5, 0.5, 0.9],
        "RabbitCity" => [1.0, 0.8, 0.2, 0.9],
        "RabbitTown" => [2.0, 0.6, 0.0, 0.9],
        _ => return None,
    })
}

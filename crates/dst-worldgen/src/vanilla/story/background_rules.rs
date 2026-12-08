// Build 763928. Static site attributes from map/rooms/forest, map/rooms.lua, and map/storygen.lua.
use super::background::RoomTemplate;

pub(super) fn background_name(task: &str) -> Option<&'static str> {
    Some(match task {
        "Make a pick" | "Beeeees!" | "Killer bees!" | "Make a Beehat" | "Frogs and bugs"
        | "MooseBreedingTask" => "BGGrass",
        "Dig that rock" => "BGNoise",
        "Great Plains" | "The hunters" => "BGSavanna",
        "Squeltch" => "BGMarsh",
        "Speak to the king" | "Mole Colony Deciduous" => "BGDeciduous",
        "Forest hunters"
        | "For a nice walk"
        | "Befriend the pigs"
        | "Speak to the king classic" => "BGForest",
        "Badlands" => "BGBadlands",
        "Lightning Bluff" => "BGLightningBluff",
        "Kill the spiders" | "Mole Colony Rocks" => "BGRocky",
        "Magic meadow" => "Clearing",
        "MoonIsland_IslandShards"
        | "MoonIsland_Beach"
        | "MoonIsland_Forest"
        | "MoonIsland_Mine" => "Empty_Cove",
        "MoonIsland_Baths" => "MoonIsland_Meadows",
        "LOOP_BLANK1" => "BGImpassable",
        _ => return super::cave_rules::background(task),
    })
}

pub(super) fn room_metadata(name: &str) -> Option<RoomTemplate> {
    let (tile, kind, connection, colour) = match name {
        "BGBadlands"
        | "BGLightningBluff"
        | "Badlands"
        | "BuzzardyBadlands"
        | "DragonflyArena"
        | "HoundyBadlands"
        | "LightningBluffAntlion"
        | "LightningBluffLightning"
        | "LightningBluffOasis" => (123, 0, 1, [0.3, 0.2, 0.1, 0.3]),
        "BGDeciduous" => (30, 0, 1, [0.1, 0.8, 0.1, 0.5]),
        "BGForest" => (7, 0, 1, [0.1, 0.8, 0.1, 0.5]),
        "BGGrass" => (6, 0, 1, [0.5, 0.8, 0.5, 0.5]),
        "BGImpassable" => (1, 1, 1, [0.6, 0.35, 0.8, 0.5]),
        "BGMarsh" => (8, 0, 1, [0.6, 0.2, 0.8, 0.5]),
        "BGNoise" => (125, 0, 1, [0.66, 0.66, 0.66, 0.5]),
        "BGRocky" => (3, 0, 1, [0.66, 0.66, 0.66, 0.5]),
        "BGSavanna" => (5, 0, 1, [0.8, 0.8, 0.2, 0.5]),
        "BarePlain" => (5, 0, 1, [0.5, 0.5, 0.45, 0.5]),
        "BeeClearing" | "BeeQueenBee" => (6, 0, 1, [0.8, 1.0, 0.8, 0.5]),
        "BeefalowPlain" => (5, 0, 1, [0.45, 0.5, 0.85, 0.5]),
        "Blank" => (1, 1, 1, [1.0, 1.0, 1.0, 0.1]),
        "Clearing" | "MoonbaseOne" => (7, 0, 1, [0.8, 0.5, 0.6, 0.5]),
        "CrappyDeepForest" | "DeepForest" => (7, 0, 1, [0.0, 0.9, 0.0, 0.5]),
        "CritterDen" => (125, 0, 1, [0.5, 0.6, 0.08, 0.1]),
        "DeciduousClearing"
        | "DeciduousMole"
        | "DeepDeciduous"
        | "MagicalDeciduous"
        | "MolesvilleDeciduous" => (30, 0, 1, [0.0, 0.9, 0.0, 0.5]),
        "Empty_Cove" => (1, 1, 1, [1.0, 1.0, 1.0, 0.3]),
        "FlowerPatch" | "GrassyMoleColony" => (6, 0, 1, [0.5, 1.0, 0.8, 0.5]),
        "CrappyForest" | "Forest" | "ForestMole" => (7, 0, 1, [0.5, 0.6, 0.08, 0.1]),
        "Graveyard" => (7, 0, 1, [0.01, 0.01, 0.1, 0.5]),
        "MandrakeHome" => (6, 0, 1, [0.3, 0.4, 0.8, 0.3]),
        "Marsh" => (8, 0, 1, [0.45, 0.75, 0.45, 0.5]),
        "MoonIsland_Beach" => (42, 0, 1, [0.3, 0.2, 0.1, 0.3]),
        "MoonIsland_Blank" => (1, 0, 0, [0.3, 0.2, 0.1, 0.3]),
        "MoonIsland_Baths" | "MoonIsland_Forest" | "MoonIsland_Meadows" => {
            (43, 0, 0, [0.3, 0.2, 0.1, 0.3])
        }
        "MoonIsland_IslandShard" => (122, 7, 1, [0.3, 0.2, 0.1, 0.3]),
        "MoonIsland_Mine" => (121, 0, 0, [0.3, 0.2, 0.1, 0.3]),
        "MooseGooseBreedingGrounds" => (6, 0, 1, [0.2, 0.0, 0.2, 0.3]),
        "PigKingdom" => (6, 0, 1, [0.8, 0.8, 0.1, 0.5]),
        "PigVillage" => (6, 0, 1, [0.3, 0.8, 0.5, 0.5]),
        "Plain" => (5, 0, 1, [0.8, 0.4, 0.4, 0.5]),
        "Pondopolis" | "WalrusHut_Grassy" => (6, 0, 1, [0.3, 0.2, 0.5, 0.5]),
        "Rocky" => (4, 0, 1, [0.55, 0.75, 0.75, 0.5]),
        "GenericRockyNoThreat" | "MolesvilleRocky" | "RockyBuzzards" => {
            (3, 0, 1, [0.55, 0.75, 0.75, 0.5])
        }
        "START" => (7, 0, 1, [0.0, 1.0, 1.0, 0.8]),
        "SlightlyMermySwamp" => (8, 0, 1, [0.5, 0.18, 0.35, 0.5]),
        "SpiderVillage" | "WalrusHut_Rocky" => (3, 0, 1, [0.3, 0.2, 0.5, 0.5]),
        "WalrusHut_Plains" => (5, 0, 1, [0.3, 0.2, 0.5, 0.5]),
        "Waspnests" => (6, 0, 1, [0.9, 0.1, 0.1, 0.3]),
        "LOOP_BLANK_SUB" | "blocker_blank" => (1, 1, 1, [0.3, 0.8, 0.5, 0.5]),
        "REGION_LINK_SUB" => (201, 2, 1, [0.3, 0.8, 0.5, 0.5]),
        _ => return super::cave_rules::site(name),
    };
    Some(RoomTemplate {
        tile,
        kind,
        connection,
        colour,
    })
}

// GetExtrasForRoom keeps TAG results. ITEM, STATIC and GLOBALTAG affect other generation stages.
pub(super) fn template_tags(template: &str) -> &'static [&'static str] {
    match template {
        "BGDeciduous"
        | "DeciduousClearing"
        | "DeciduousMole"
        | "DeepDeciduous"
        | "GenericRockyNoThreat"
        | "Plain"
        | "Rocky"
        | "BarePlain"
        | "GrassyMoleColony"
        | "MagicalDeciduous"
        | "Marsh"
        | "MolesvilleDeciduous"
        | "RockyBuzzards"
        | "BGForest"
        | "BGNoise"
        | "CrappyDeepForest"
        | "ForestMole"
        | "DeepForest"
        | "CrappyForest"
        | "Forest"
        | "Clearing"
        | "BGGrass"
        | "FlowerPatch"
        | "BGMarsh"
        | "BGRocky"
        | "BGSavanna" => &["ExitPiece"],
        "BGLightningBluff"
        | "LightningBluffAntlion"
        | "LightningBluffLightning"
        | "LightningBluffOasis" => &["RoadPoison", "sandstorm"],
        "MooseGooseBreedingGrounds" | "Waspnests" => &["ForceConnected", "RoadPoison"],
        "Graveyard" => &["Town", "Mist"],
        "PigKingdom" | "PigVillage" => &["Town"],
        "MoonIsland_Baths" | "MoonIsland_IslandShard" | "MoonbaseOne" => &["RoadPoison"],
        "Empty_Cove" | "MoonIsland_Blank" => &["ForceDisconnected", "RoadPoison"],
        "blocker_blank" | "REGION_LINK_SUB" | "LOOP_BLANK_SUB" => {
            &["RoadPoison", "ForceDisconnected"]
        }
        _ => super::cave_rules::template_tags(template),
    }
}

// Tasks add their room_tags to every authored room on the lunar island.
pub(super) fn task_tags(task: &str) -> &'static [&'static str] {
    match task {
        "MoonIsland_IslandShards" => &[
            "RoadPoison",
            "nohunt",
            "nohasslers",
            "lunacyarea",
            "not_mainland",
        ],
        "MoonIsland_Forest" | "MoonIsland_Baths" | "MoonIsland_Mine" | "MoonIsland_Beach" => &[
            "RoadPoison",
            "moonhunt",
            "nohasslers",
            "lunacyarea",
            "not_mainland",
        ],
        _ => super::cave_rules::task_tags(task),
    }
}

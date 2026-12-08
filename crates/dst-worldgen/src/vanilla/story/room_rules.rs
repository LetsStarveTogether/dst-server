// Build 763928, map/tasks/dst_tasks_forestworld.lua. Level:EnqueueATask deep-copies
// room_choices before Story traverses it. Order below is the resulting Lua 5.1 slot order.
use super::rooms::RoomCount::{self, Extra, Fixed, Range};

pub(super) fn rooms(task: &str) -> Option<&'static [(&'static str, RoomCount)]> {
    Some(match task {
        "Make a pick" => &[
            ("Clearing", Fixed(1)),
            ("Plain", Range(2, 3)),
            ("BarePlain", Fixed(1)),
            ("Forest", Range(2, 3)),
        ],
        "Dig that rock" => &[
            ("Rocky", Range(2, 3)),
            ("CritterDen", Fixed(1)),
            ("Clearing", Range(1, 3)),
            ("Graveyard", Fixed(1)),
            ("Forest", Range(1, 3)),
        ],
        "Great Plains" => &[
            ("Clearing", Fixed(2)),
            ("Plain", Range(2, 3)),
            ("BeefalowPlain", Range(2, 3)),
        ],
        "Squeltch" => &[("Marsh", Range(6, 3)), ("SlightlyMermySwamp", Fixed(1))],
        "Beeeees!" => &[
            ("BeeClearing", Fixed(1)),
            ("Forest", Range(0, 3)),
            ("BeeQueenBee", Fixed(1)),
            ("FlowerPatch", Range(1, 3)),
        ],
        "Speak to the king" => &[
            ("PigKingdom", Fixed(1)),
            ("MagicalDeciduous", Fixed(1)),
            ("DeepDeciduous", Range(4, 3)),
        ],
        "Forest hunters" => &[
            ("WalrusHut_Grassy", Fixed(1)),
            ("Forest", Fixed(1)),
            ("Clearing", Fixed(1)),
            ("DeepForest", Fixed(1)),
            ("MoonbaseOne", Fixed(1)),
            ("ForestMole", Fixed(2)),
        ],
        "For a nice walk" => &[
            ("BeefalowPlain", Fixed(1)),
            ("DeepForest", Range(2, 3)),
            ("MandrakeHome", Range(2, 3)),
            ("Forest", Range(1, 3)),
        ],
        "Badlands" => &[
            ("DragonflyArena", Fixed(1)),
            ("HoundyBadlands", Extra(0.33)),
            ("Badlands", Fixed(2)),
            ("BarePlain", Fixed(1)),
            ("BuzzardyBadlands", Extra(0.5)),
        ],
        "Lightning Bluff" => &[
            ("LightningBluffLightning", Fixed(1)),
            ("LightningBluffAntlion", Fixed(1)),
            ("BGLightningBluff", Fixed(2)),
            ("LightningBluffOasis", Fixed(1)),
        ],
        "Befriend the pigs" => &[
            ("PigVillage", Fixed(1)),
            ("Clearing", Fixed(1)),
            ("DeepForest", Range(1, 3)),
            ("Forest", Range(2, 3)),
            ("Marsh", Range(1, 3)),
        ],
        "Kill the spiders" => &[
            ("Clearing", Fixed(1)),
            ("CrappyDeepForest", Range(1, 3)),
            ("CrappyForest", Range(1, 3)),
            ("SpiderVillage", Fixed(2)),
        ],
        "Killer bees!" => &[
            ("Waspnests", Range(1, 3)),
            ("Forest", Range(1, 3)),
            ("FlowerPatch", Range(1, 3)),
        ],
        "Make a Beehat" => &[("Rocky", Range(1, 3)), ("FlowerPatch", Range(1, 3))],
        "The hunters" => &[
            ("WalrusHut_Grassy", Fixed(1)),
            ("BGGrass", Fixed(2)),
            ("WalrusHut_Rocky", Fixed(1)),
            ("WalrusHut_Plains", Fixed(1)),
            ("BGRocky", Fixed(2)),
            ("Clearing", Fixed(2)),
        ],
        "Magic meadow" => &[("Clearing", Fixed(2)), ("Pondopolis", Fixed(2))],
        "Frogs and bugs" => &[
            ("BeeClearing", Fixed(1)),
            ("FlowerPatch", Range(2, 3)),
            ("Clearing", Fixed(2)),
            ("Pondopolis", Fixed(1)),
            ("GrassyMoleColony", Fixed(1)),
        ],
        "Mole Colony Deciduous" => &[
            ("DeciduousMole", Fixed(2)),
            ("MolesvilleDeciduous", Fixed(1)),
            ("DeepDeciduous", Fixed(2)),
            ("DeciduousClearing", Fixed(1)),
        ],
        "Mole Colony Rocks" => &[
            ("MolesvilleRocky", Fixed(1)),
            ("RockyBuzzards", Fixed(1)),
            ("GenericRockyNoThreat", Range(3, 3)),
        ],
        "MooseBreedingTask" => &[("MooseGooseBreedingGrounds", Fixed(1))],
        "MoonIsland_IslandShards" => &[
            ("MoonIsland_IslandShard", Range(4, 2)),
            ("Empty_Cove", Fixed(2)),
        ],
        "MoonIsland_Beach" => &[("MoonIsland_Beach", Fixed(2))],
        "MoonIsland_Forest" => &[("MoonIsland_Forest", Fixed(3))],
        "MoonIsland_Mine" => &[("MoonIsland_Mine", Fixed(3))],
        "MoonIsland_Baths" => &[
            ("MoonIsland_Meadows", Fixed(2)),
            ("MoonIsland_Baths", Fixed(2)),
        ],
        "Speak to the king classic" => &[("PigKingdom", Fixed(1)), ("DeepForest", Range(4, 3))],
        _ => return None,
    })
}

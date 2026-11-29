// Build 763928: map/lockandkey.lua and map/tasks/{forest,dst_tasks_forestworld}.lua.
// Grants stop at Lua's first nil (for example the missing SILK entry in Squeltch).
pub(super) type Key = u8;

const PICKAXE: Key = 2;
const AXE: Key = 3;
const GRASS: Key = 4;
const STONE: Key = 5;
const WOOD: Key = 6;
const MEAT: Key = 7;
const PIGS: Key = 8;
const FIRE: Key = 9;
const POOP: Key = 10;
const WOOL: Key = 11;
const HONEY: Key = 13;
const GOLD: Key = 14;
const BEEHAT: Key = 15;
const TRINKETS: Key = 16;
const WALRUS: Key = 22;
const SPIDERS: Key = 23;
const HOUNDS: Key = 24;
const MERMS: Key = 25;
const CHESSMEN: Key = 27;
const TENTACLES: Key = 28;
const TIER1: Key = 30;
const TIER2: Key = 31;
const TIER3: Key = 32;
const TIER4: Key = 33;
const TIER5: Key = 34;

const ISLAND_TIER2: Key = 68;
const ISLAND_TIER3: Key = 69;
const ISLAND_TIER4: Key = 70;

const LOCK_ADVANCED_COMBAT: &[Key] = &[GOLD, HONEY];
const LOCK_BASIC_COMBAT: &[Key] = &[AXE, PIGS];
const LOCK_BEEHIVE: &[Key] = &[AXE];
const LOCK_KILLERBEES: &[Key] = &[BEEHAT];
const LOCK_MONSTERS_DEFEATED: &[Key] = &[WALRUS, SPIDERS, HOUNDS, MERMS, TENTACLES, CHESSMEN];
const LOCK_NONE: &[Key] = &[];
const LOCK_PIGGIFTS: &[Key] = &[MEAT, AXE, PICKAXE];
const LOCK_PIGKING: &[Key] = &[TRINKETS];
const LOCK_ROCKS: &[Key] = &[PICKAXE];
const LOCK_SPIDERDENS: &[Key] = &[PIGS, FIRE, AXE, PICKAXE, HONEY];
const LOCK_SPIDERS_DEFEATED: &[Key] = &[SPIDERS];
const LOCK_TIER1: &[Key] = &[TIER1, TIER2];
const LOCK_TIER2: &[Key] = &[TIER2, TIER3];
const LOCK_TIER3: &[Key] = &[TIER3, TIER4];
const LOCK_TIER4: &[Key] = &[TIER4, TIER5];
const LOCK_TREES: &[Key] = &[AXE, PIGS];

pub(super) struct Rule {
    pub locks: &'static [&'static [Key]],
    pub grants: &'static [Key],
}

// The locks of each task follow pairs() after the game copies their integer IDs into a table.
pub(super) fn rule(task: &str) -> Option<Rule> {
    let (locks, grants): (&'static [&'static [Key]], &'static [Key]) = match task {
        "Make a pick" => (&[LOCK_NONE], &[PICKAXE, AXE, GRASS, WOOD, TIER1]),
        "Dig that rock" => (&[LOCK_ROCKS], &[TRINKETS, STONE, WOOD, TIER1]),
        "Great Plains" => (
            &[LOCK_BASIC_COMBAT, LOCK_TIER1, LOCK_ROCKS],
            &[MEAT, POOP, WOOL, GRASS, TIER2],
        ),
        "Squeltch" => (&[LOCK_SPIDERDENS, LOCK_TIER2], &[MEAT]),
        "Beeeees!" => (&[LOCK_BEEHIVE, LOCK_TIER1], &[HONEY, TIER2]),
        "Speak to the king" | "Speak to the king classic" => {
            (&[LOCK_PIGKING, LOCK_TIER2], &[PIGS, GOLD, TIER3])
        }
        "Forest hunters" => (
            &[LOCK_MONSTERS_DEFEATED, LOCK_ADVANCED_COMBAT, LOCK_TIER3],
            &[WALRUS, TIER4],
        ),
        "Badlands" => (
            &[LOCK_MONSTERS_DEFEATED, LOCK_ADVANCED_COMBAT, LOCK_TIER4],
            &[HOUNDS, TIER5],
        ),
        "For a nice walk" => (
            &[LOCK_BASIC_COMBAT, LOCK_TIER2],
            &[POOP, WOOL, WOOD, GRASS, TIER2],
        ),
        "Lightning Bluff" => (&[LOCK_SPIDERS_DEFEATED], &[PICKAXE, TIER2]),
        "Befriend the pigs" => (
            &[LOCK_PIGGIFTS, LOCK_TIER1],
            &[PIGS, MEAT, GRASS, WOOD, TIER2],
        ),
        "Kill the spiders" => (
            &[LOCK_MONSTERS_DEFEATED, LOCK_SPIDERDENS, LOCK_TIER3],
            &[SPIDERS, TIER4],
        ),
        "Killer bees!" => (&[LOCK_KILLERBEES, LOCK_TIER3], &[HONEY, TIER3]),
        "Make a Beehat" => (
            &[LOCK_SPIDERS_DEFEATED, LOCK_TIER1],
            &[BEEHAT, GRASS, TIER1],
        ),
        "The hunters" => (
            &[LOCK_MONSTERS_DEFEATED, LOCK_ADVANCED_COMBAT, LOCK_TIER4],
            &[WALRUS, TIER5],
        ),
        "Magic meadow" => (&[LOCK_TIER1], &[GRASS, MEAT, TIER1]),
        "Frogs and bugs" => (
            &[LOCK_BASIC_COMBAT, LOCK_TIER1],
            &[MEAT, GRASS, HONEY, TIER2],
        ),
        "Mole Colony Deciduous" => (&[LOCK_TIER1], &[TIER2]),
        "Mole Colony Rocks" => (&[LOCK_TIER1], &[]),
        "MooseBreedingTask" => (&[LOCK_TREES, LOCK_TIER2], &[PIGS, WOOD, MEAT, TIER2]),
        "MoonIsland_IslandShards" => (&[], &[ISLAND_TIER2]),
        "MoonIsland_Beach" => (&[&[ISLAND_TIER2]], &[ISLAND_TIER3]),
        "MoonIsland_Baths" => (&[&[ISLAND_TIER3]], &[ISLAND_TIER4]),
        "MoonIsland_Forest" | "MoonIsland_Mine" => (&[&[ISLAND_TIER4]], &[]),
        _ => return super::cave_rules::locks(task),
    };
    Some(Rule { locks, grants })
}

//! Ordered static layout requests from the standard forest and cave rooms.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use super::{CaveStory, ConnectedRegions, LuaTable, PlacedLayout, RoomGraph, RoomNode, WorldRng};

#[derive(Debug, Copy, Clone, Serialize)]
pub struct LayoutRule<'a> {
    pub room: &'a str,
    pub layout: &'static str,
    pub quantity: LayoutQuantity,
}

#[derive(Debug, Copy, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutQuantity {
    Fixed(u8),
    Range(u8, u8),
    MushroomRing,
    LivingTree,
    InsanePighouse,
    VillageSquare,
    CropCircle,
    TreeFarm,
    MoonTrees,
}

impl LayoutRule<'_> {
    /// Evaluate when the previous layout has finished placing its entities and consuming the RNG.
    pub(in crate::vanilla) fn count(&self, area: usize, rng: &mut WorldRng) -> usize {
        use LayoutQuantity::*;
        match self.quantity {
            Fixed(count) => usize::from(count),
            Range(min, max) => usize::from(min) + rng.offset(usize::from(max - min) + 1),
            MushroomRing => usize::from(rng.offset(1001) > 985),
            LivingTree => usize::from(rng.unit() > 0.55),
            InsanePighouse => usize::from(rng.offset(1000) + 1 > 995),
            VillageSquare => usize::from(rng.unit() > 0.97),
            CropCircle => rng.offset(2),
            TreeFarm if rng.unit() > 0.97 => 1 + rng.offset(2),
            TreeFarm => 0,
            MoonTrees => 2 + (area / 75).max(1),
        }
    }
}

impl ConnectedRegions<'_> {
    /// Layout rules in the order evaluated by ConvertGround, including rules that may yield zero.
    pub fn ground_layout_rules(&self) -> Vec<LayoutRule<'_>> {
        self.layout_rules(&self.topology_graphs())
    }

    pub(super) fn layout_rules<'a>(&'a self, graphs: &[&'a RoomGraph]) -> Vec<LayoutRule<'a>> {
        let regions = [&self.story.mainland, &self.story.lunar];
        let mut extras = HashMap::new();
        let mut claimed = HashSet::new();
        for region in regions {
            // GetExtrasForRoom consumes each tag on its first room during story construction.
            for room in region.rooms_in_tag_order() {
                for &layout in tag_layouts(room.template) {
                    if claimed.insert(layout) {
                        let layout = if layout == "Terrarium_Spawner" {
                            let Some(terrarium) = &region.decorations.terrarium else {
                                continue;
                            };
                            terrarium.name
                        } else {
                            layout
                        };
                        extras
                            .entry(room.id.as_str())
                            .or_insert_with(Vec::new)
                            .push(layout);
                    }
                }
            }
        }
        ground_layout_rules(
            graphs,
            regions.into_iter().flat_map(|r| &r.decorations.placements),
            extras,
            "DefaultStart",
        )
    }
}

impl CaveStory {
    pub(super) fn layout_rules<'a>(&'a self, graphs: &[&'a RoomGraph]) -> Vec<LayoutRule<'a>> {
        let mut extras = HashMap::new();
        if let Some(bat) = &self.bat_cave {
            let graph = self
                .region
                .graphs
                .iter()
                .find(|g| g.task == bat.task)
                .unwrap();
            extras.insert(graph.nodes[bat.node].id.as_str(), vec![bat.name]);
        }
        ground_layout_rules(
            graphs,
            &self.region.decorations.placements,
            extras,
            "CaveStart",
        )
    }
}

fn ground_layout_rules<'a>(
    graphs: &[&'a RoomGraph],
    placements: impl IntoIterator<Item = &'a PlacedLayout>,
    mut extras: HashMap<&'a str, Vec<&'static str>>,
    start_layout: &'static str,
) -> Vec<LayoutRule<'a>> {
    let tasks: HashMap<_, _> = graphs.iter().map(|&graph| (graph.task, graph)).collect();
    let mut assigned: HashMap<&str, Vec<&str>> = HashMap::new();
    for added in placements {
        let room = &tasks[added.task].nodes[added.node];
        assigned.entry(&room.id).or_default().push(added.name);
    }
    let mut rules = Vec::new();
    for room in flattened_rooms(graphs) {
        let room_id = room.id.as_str();
        let mut counts = LuaTable::new();
        if room_id == "START" {
            counts.insert_new(start_layout, LayoutQuantity::Fixed(1));
        } else {
            for &(layout, quantity) in template_layouts(room.template) {
                counts.insert_new(layout, quantity);
            }
        }
        for layout in assigned.remove(room_id).into_iter().flatten() {
            counts.insert(layout, LayoutQuantity::Fixed(1));
        }
        rules.extend(
            counts
                .entries()
                .chain(
                    extras
                        .remove(room_id)
                        .into_iter()
                        .flatten()
                        .map(|name| (name, LayoutQuantity::Fixed(1))),
                )
                .map(|(layout, quantity)| LayoutRule {
                    room: room_id,
                    layout,
                    quantity,
                }),
        );
    }
    rules
}

// Native pairs order of the authored room tables, which Story:GetRoom deep copies into fresh tables.
fn template_layouts(name: &str) -> &'static [(&'static str, LayoutQuantity)] {
    use LayoutQuantity::*;
    match name {
        "DragonflyArena" => &[("DragonflyArena", Fixed(1))],
        "MagicalDeciduous" => &[
            ("DeciduousPond", Fixed(1)),
            // Disabled event entries still occupy their Lua table slots.
            ("HalloweenPumpkinCarving", Fixed(0)),
        ],
        "DeciduousClearing" | "Clearing" => &[("MushroomRingLarge", MushroomRing)],
        "LightningBluffAntlion" => &[("AntlionSpawningGround", Fixed(1))],
        "LightningBluffOasis" => &[("Oasis", Fixed(1))],
        "MandrakeHome" => &[("InsanePighouse", InsanePighouse)],
        "PigVillage" => &[("VillageSquare", VillageSquare), ("Farmplot", Range(2, 5))],
        "PigKingdom" => &[
            ("DefaultPigking", Fixed(1)),
            ("HalloweenPumpkins", Fixed(0)),
            ("TreeFarm", TreeFarm),
            ("CropCircle", CropCircle),
        ],
        "DeepForest" => &[("LivingTree", LivingTree)],
        "MoonbaseOne" => &[("MoonbaseOne", Fixed(1))],
        "BGMarsh" | "Marsh" => &[("MushroomRingMedium", MushroomRing)],
        "MoonIsland_Forest" => &[("MoonTreeHiddenAxe", Fixed(1)), ("moontrees_2", MoonTrees)],
        "CaveExitRoom" => &[("CaveExit", Fixed(1))],
        "GreenMushSinkhole" => &[("EvergreenSinkhole", Fixed(1))],
        "SinkholeCopses" | "TentaclesAndTrees" => &[("EvergreenSinkhole", Fixed(3))],
        "GreenMushRabbits" | "RabbitTown" => &[("RabbitTown", Fixed(1))],
        "MudWithRabbit" => &[("RabbitHermit", Fixed(1))],
        "RabbitCity" => &[("RabbitCity", Fixed(1))],
        "MilitaryEntrance" => &[("MilitaryEntrance", Fixed(1))],
        "Barracks" => &[("Barracks", Fixed(1))],
        "Bishops" => &[("Barracks2", Fixed(1))],
        "SacredBarracks" => &[("SacredBarracks", Fixed(1))],
        "Spiral" => &[("Spiral", Fixed(1))],
        "BrokenAltar" => &[("BrokenAltar", Fixed(1))],
        "Altar" => &[("AltarRoom", Fixed(1))],
        "RuinedGuarden" => &[("WalledGarden", Fixed(1))],
        "ArchiveMazeEntrance" => &[("GrottoPoolSmall", Fixed(1))],
        "MoonMushForest" => &[("GrottoPoolSmall", Fixed(4)), ("GrottoPoolBig", Fixed(1))],
        "SinkholeOasis" => &[("PondSinkhole", Fixed(1))],
        "GrasslandSinkhole" => &[("GrassySinkhole", Fixed(1))],
        "TentacleMud" => &[("Mudlights", Fixed(6))],
        "ToadstoolArenaMud" | "ToadstoolArenaCave" => &[("ToadstoolArena", Fixed(1))],
        "CentipedeNest" => &[("CentipedeNest", Fixed(1))],
        "Vacant" => &[
            ("CornerWall", Range(2, 3)),
            ("CornerWall2", Range(2, 3)),
            ("StraightWall2", Range(2, 3)),
            ("StraightWall", Range(2, 3)),
        ],
        _ => &[],
    }
}

fn tag_layouts(name: &str) -> &'static [&'static str] {
    match name {
        "BGBadlands" | "BGMarsh" | "BGRocky" | "BGSavanna" => &["Charlie1"],
        "BGDeciduous" => &["Charlie2", "Charlie1"],
        "BGForest" => &[
            "StagehandGarden",
            "Terrarium_Spawner",
            "Charlie2",
            "Charlie1",
        ],
        "BGGrass" => &["StagehandGarden", "Charlie2", "Charlie1"],
        "DeepForest" => &["junk_yard", "Balatro"],
        "Forest" | "CrappyForest" => &["Balatro"],
        "Clearing" => &["StagehandGarden", "Balatro"],
        "FlowerPatch" => &["StagehandGarden"],
        _ => &[],
    }
}

/// GetNodes(true) copies each child's node table into a shared Lua table.
pub(super) fn flattened_rooms<'a>(graphs: &[&'a RoomGraph]) -> impl Iterator<Item = &'a RoomNode> {
    let mut flattened = LuaTable::new();
    for &graph in graphs {
        for index in graph.copied_order() {
            let room = &graph.nodes[index];
            flattened.insert_new(room.id.as_str(), room);
        }
    }
    flattened.entries().map(|(_, room)| room)
}

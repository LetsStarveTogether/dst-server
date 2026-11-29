use anyhow::{Context, Result};
use serde::Serialize;

use super::background_rules::{task_tags, template_tags};
use super::{PlacedLayout, cave_rules, room_rules};
use crate::vanilla::{WorldRng, table::LuaTable};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomNode {
    pub id: String,
    pub name: &'static str,
    /// Original room template, including when a background or start node has its own display name.
    pub template: &'static str,
    pub entrance: bool,
    pub entrance_weight: u8,
    pub exit_weight: u8,
}

/// Native flags applied to a site's links after the graph layout has been committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TerrainFlags {
    pub clear_links: bool,
    pub force_connected: bool,
    pub road_poison: bool,
}

impl RoomNode {
    /// Resolve the room and task tags used by Graph::ApplyPoisonTag.
    pub fn terrain_flags(&self) -> TerrainFlags {
        let room = template_tags(self.template);
        let task = self.id.split_once(':').map_or("", |(task, _)| task);
        let task = task_tags(task);
        let has = |tag| room.contains(&tag) || task.contains(&tag);
        TerrainFlags {
            clear_links: has("ForceDisconnected"),
            force_connected: has("ForceConnected"),
            road_poison: has("RoadPoison"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomGraph {
    pub task: &'static str,
    /// Local indices follow the game's node creation order.
    pub nodes: Vec<RoomNode>,
    /// Endpoints preserve the order passed to WorldSim:AddLink.
    pub edges: Vec<[usize; 2]>,
}

#[derive(Clone, Copy)]
pub(super) enum RoomCount {
    Fixed(usize),
    /// Lower endpoint and number of values.
    Range(usize, usize),
    /// One room, plus a second with this probability.
    Extra(f64),
}

impl RoomCount {
    fn sample(self, rng: &mut WorldRng) -> usize {
        match self {
            Self::Fixed(count) => count,
            Self::Range(first, width) => first + rng.offset(width),
            Self::Extra(chance) => 1 + usize::from(rng.unit() < chance),
        }
    }
}

/// Surface task rooms in build 763928 defer their prefab count functions, including
/// event-dependent counts, to Populate.
pub(super) fn generate(
    task: &'static str,
    rng: &mut WorldRng,
    bat_cave: &mut Option<PlacedLayout>,
    attempt: u8,
) -> Result<RoomGraph> {
    let choices = room_rules::rooms(task)
        .or_else(|| cave_rules::rooms(task))
        .with_context(|| format!("no room rules for {task}"))?;
    let entrance = match task {
        "ArchiveMaze" => Some("ArchiveMazeEntrance"),
        "AtriumMaze" => Some("AtriumMazeEntrance"),
        "BlueForest" => Some("PitRoom"),
        "Military" | "MilitaryPits" => Some("MilitaryEntrance"),
        "Residential" | "Residential2" => Some("RuinedCityEntrance"),
        "Sacred" | "SacredAltar" => Some("BridgeEntrance"),
        "TheLabyrinth" => Some("LabyrinthEntrance"),
        "Killer bees!" => Some("Waspnests"),
        "MoonIsland_Beach" => Some("MoonIsland_Blank"),
        _ => None,
    };
    let mut stack = Vec::new();
    if let Some(room) = entrance {
        // GenerateNodesFromTask rolls even for an entrance with no chance override.
        rng.unit();
        if task == "BlueForest" && attempt == 1 {
            // The first generation replaces the level's one-element array with its chosen room.
            rng.pairs_index(1);
        }
        stack.push((room, true));
    }
    for &(room, count) in choices {
        stack.extend(std::iter::repeat_n((room, false), count.sample(rng)));
    }
    let nodes: Vec<_> = stack
        .into_iter()
        .rev()
        .enumerate()
        .map(|(index, (name, entrance))| {
            let entrance_weight = u8::from(!matches!(
                name,
                "MoonIsland_Baths"
                    | "Empty_Cove"
                    | "CentipedeNest"
                    | "VentsRoom_exit"
                    | "MoonMushForest"
            ));
            let exit_weight = u8::from(!matches!(
                name,
                "MoonIsland_Meadows" | "Empty_Cove" | "RockTreeRoom" | "MoonMushForest_entrance"
            ));
            RoomNode {
                id: format!("{task}:{index}:{name}"),
                name,
                template: name,
                entrance,
                entrance_weight,
                exit_weight,
            }
        })
        .collect();
    let edges = (1..nodes.len()).map(|index| [index, index - 1]).collect();
    let mut graph = RoomGraph { task, nodes, edges };
    if task == "BigBatCave"
        && let Some(node) = graph
            .nodes
            .iter()
            .position(|room| room.name == "FernyBatCave")
    {
        let candidates = ["bat_boss_cave1", "bat_boss_cave2", "bat_boss_cave3"];
        *bat_cave = rng
            .pick(&candidates)
            .map(|name| PlacedLayout { task, node, name });
    }
    let order = graph.table_order();
    if matches!(
        task,
        "MoonIsland_IslandShards"
            | "MoonIsland_Beach"
            | "CentipedeCaveTask"
            | "ArchiveMaze"
            | "AtriumMaze"
    ) {
        graph.close_chain(&order);
    }
    let crosslinks = if task == "MoonIsland_IslandShards" {
        2
    } else {
        1
    };
    graph.crosslink(&order, crosslinks, rng);
    Ok(graph)
}

impl RoomGraph {
    fn node_table(&self) -> LuaTable<&str, usize> {
        let mut slots = LuaTable::new();
        for (index, node) in self.nodes.iter().enumerate() {
            slots.insert_new(node.id.as_str(), index);
        }
        slots
    }

    pub(super) fn table_order(&self) -> Vec<usize> {
        self.node_table()
            .entries()
            .map(|(_, index)| index)
            .collect()
    }

    /// Graph:GetNodes(false) copies the original table in slot order before iterating.
    pub(super) fn copied_order(&self) -> Vec<usize> {
        self.node_table()
            .copy_pairs()
            .entries()
            .map(|(_, index)| index)
            .collect()
    }

    pub(super) fn explicit_entrance(&self) -> Option<usize> {
        self.nodes.iter().position(|room| room.entrance)
    }

    pub(super) fn random_exit(&self, rng: &mut WorldRng) -> Result<usize> {
        self.weighted(rng, |room| room.exit_weight)
    }

    pub(super) fn random_entrance(&self, rng: &mut WorldRng) -> Result<usize> {
        self.weighted(rng, |room| room.entrance_weight)
    }

    fn weighted(&self, rng: &mut WorldRng, weight: impl Fn(&RoomNode) -> u8) -> Result<usize> {
        let mut choices = LuaTable::new();
        let mut total = 0;
        // The game builds a second dictionary of eligible nodes, then iterates that dictionary.
        for index in self.table_order() {
            let room = &self.nodes[index];
            let weight = weight(room);
            if !room.entrance && weight > 0 {
                choices.insert_new(room.id.as_str(), (index, weight));
                total += u32::from(weight);
            }
        }
        let mut threshold = rng.unit() * f64::from(total);
        for (_, (index, weight)) in choices.entries() {
            threshold -= f64::from(weight);
            if threshold <= 0.0 {
                return Ok(index);
            }
        }
        anyhow::bail!("no eligible room in {}", self.task)
    }

    fn close_chain(&mut self, order: &[usize]) {
        let last = self.nodes.len() - 1;
        let mut endpoints = order
            .iter()
            .copied()
            .filter(|&index| index == 0 || index == last);
        if let (Some(a), Some(b)) = (endpoints.next(), endpoints.next()) {
            // A blocking entrance cannot serve as the loop endpoint.
            let neighbor = |index: usize| {
                if !self.nodes[index].entrance {
                    index
                } else if index == 0 {
                    1
                } else {
                    last - 1
                }
            };
            self.edges.push([neighbor(a), neighbor(b)]);
        }
    }

    fn crosslink(&mut self, order: &[usize], mut remaining: usize, rng: &mut WorldRng) {
        if order.len() <= 2 {
            return;
        }
        let pick = |rng: &mut WorldRng| loop {
            let room = order[rng.pairs_index(order.len())];
            if !self.nodes[room].entrance {
                break room;
            }
        };
        for _ in 0..20 {
            let a = pick(rng);
            let b = pick(rng);
            if a != b
                && !self
                    .edges
                    .iter()
                    .any(|&edge| edge == [a, b] || edge == [b, a])
            {
                self.edges.push([a, b]);
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
        }
    }
}

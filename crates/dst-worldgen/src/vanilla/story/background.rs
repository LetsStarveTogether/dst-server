use std::collections::HashMap;

use anyhow::{Context, Result};
use serde::Serialize;

use super::{RoomGraph, RoomNode, background_rules};
use crate::vanilla::{TaskLayouts, WorldRng, table::LuaTable};

// NODE_TYPE values in constants.lua.
const DEFAULT: u8 = 0;
const BLANK: u8 = 1;
const BACKGROUND: u8 = 2;
const BLOCKER: u8 = 4;
const ROOM: u8 = 5;
const BACKGROUND_ROOM: u8 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct RoomTemplate {
    pub tile: u16,
    /// NODE_TYPE and NODE_INTERNAL_CONNECTION_TYPE values passed to WorldSim:AddChild.
    pub kind: u8,
    pub connection: u8,
    pub colour: [f64; 4],
}

impl RoomNode {
    pub fn site_data(&self) -> Result<RoomTemplate> {
        let mut site = background_rules::room_metadata(self.template)
            .with_context(|| format!("unknown room template {}", self.template))?;
        if self.id == "START" {
            site.colour = [0.0, 1.0, 1.0, 0.8];
        }
        if self.entrance {
            site.kind = BLOCKER;
        } else if self.name == "background" {
            site.kind = match site.kind {
                DEFAULT => BACKGROUND,
                ROOM => BACKGROUND_ROOM,
                other => other,
            };
        }
        Ok(site)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AddedRoom {
    pub task: &'static str,
    /// Added node and directed edge in the task's RoomGraph.
    pub node: usize,
    pub edge: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlacedLayout {
    pub task: &'static str,
    pub node: usize,
    pub name: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Decorations {
    /// Each entry represents an AddChild immediately followed by its AddLink.
    pub rooms: Vec<AddedRoom>,
    /// Assignments made by Story:InsertAdditionalSetPieces, in traversal order.
    pub placements: Vec<PlacedLayout>,
    /// Extra layout selected by the first BGForest room's Terrarium_Spawner tag.
    pub terrarium: Option<PlacedLayout>,
}

pub(super) fn decorate_mainland(
    graphs: &mut [RoomGraph],
    links: &[[String; 2]],
    layouts: &[TaskLayouts],
    rng: &mut WorldRng,
) -> Result<Decorations> {
    decorate(graphs, links, layouts, rng, Some(2))
}

/// After island tasks are linked, Story only adds coves and assigns their layouts.
pub(super) fn decorate_lunar_region(
    graphs: &mut [RoomGraph],
    links: &[[String; 2]],
    layouts: &[TaskLayouts],
    rng: &mut WorldRng,
) -> Result<Decorations> {
    decorate(graphs, links, layouts, rng, None)
}

pub(super) fn decorate(
    graphs: &mut [RoomGraph],
    links: &[[String; 2]],
    layouts: &[TaskLayouts],
    rng: &mut WorldRng,
    max_background: Option<usize>,
) -> Result<Decorations> {
    let mut children = LuaTable::new();
    for (index, graph) in graphs.iter().enumerate() {
        children.insert_new(graph.task, index);
    }
    let mut external_degrees = HashMap::new();
    for id in links.iter().flatten() {
        *external_degrees.entry(id.as_str()).or_insert(0) += 1;
    }
    let mut result = Decorations::default();
    if let Some(max) = max_background {
        let mut bg_number = 0;
        for (_, &index) in children.iter() {
            result.add_background(&mut graphs[index], rng, &mut bg_number, max)?;
        }
    }
    for (_, &index) in children.iter() {
        // ArchiveMaze disables coves and the stock AddCoveNodes returns from the whole pass.
        if graphs[index].task == "ArchiveMaze" {
            break;
        }
        result.add_coves(&mut graphs[index], rng, &external_degrees)?;
    }
    for (task, &index) in children.iter() {
        if let Some(layouts) = layouts.iter().find(|layouts| layouts.id == *task) {
            result.place_layouts(&graphs[index], layouts, rng)?;
        }
    }
    Ok(result)
}

impl Decorations {
    fn add_background(
        &mut self,
        graph: &mut RoomGraph,
        rng: &mut WorldRng,
        number: &mut usize,
        max: usize,
    ) -> Result<()> {
        let template = background_rules::background_name(graph.task)
            .with_context(|| format!("no background room for {}", graph.task))?;
        for index in copied_node_order(graph) {
            if graph.nodes[index].entrance {
                for side in 1..=2 {
                    let id = format!("{}:BLOCKER_BLANK_{side}", graph.nodes[index].id);
                    self.attach(graph, index, id, "blocker_blank");
                }
            } else {
                let count = (rng.unit() * (max + 1) as f64) as usize;
                for _ in 0..count {
                    let id = format!("{}:BG_{number}:{template}", graph.task);
                    if template == "BGForest" && self.terrarium.is_none() {
                        let layouts = [
                            "Terrarium_Forest_Spiders",
                            "Terrarium_Forest_Pigs",
                            "Terrarium_Forest_Fire",
                        ];
                        self.terrarium = Some(PlacedLayout {
                            task: graph.task,
                            node: graph.nodes.len(),
                            name: layouts[rng.index(layouts.len())?],
                        });
                    }
                    self.attach(graph, index, id, template);
                    *number += 1;
                }
            }
        }
        Ok(())
    }

    fn add_coves(
        &mut self,
        graph: &mut RoomGraph,
        rng: &mut WorldRng,
        external: &HashMap<&str, usize>,
    ) -> Result<()> {
        if graph.task == "LOOP_BLANK1" {
            return Ok(());
        }
        let (template, max_edges, chance) = match graph.task {
            "CentipedeCaveTask" => ("Blank", 50, 1.0),
            "MoonIsland_IslandShards" => ("Blank", 2, 1.0),
            "MoonIsland_Beach" | "MoonIsland_Forest" | "MoonIsland_Mine" | "MoonIsland_Baths" => {
                ("Empty_Cove", 2, 1.0)
            }
            _ => ("Blank", 1, 0.35),
        };
        let mut degrees: Vec<_> = graph
            .nodes
            .iter()
            .map(|node| external.get(node.id.as_str()).copied().unwrap_or(0))
            .collect();
        for &index in graph.edges.iter().flatten() {
            degrees[index] += 1;
        }
        let mut number = 0;
        for index in copied_node_order(graph) {
            let node = &graph.nodes[index];
            if node.entrance
                || node.id == "START"
                || matches!(node.site_data()?.kind, BLANK | BACKGROUND_ROOM)
                || degrees[index] > max_edges
                || rng.unit() >= chance
            {
                continue;
            }
            let id = format!("{}:COVE_{number}:{template}", graph.task);
            self.attach(graph, index, id, template);
            number += 1;
        }
        Ok(())
    }

    fn attach(&mut self, graph: &mut RoomGraph, parent: usize, id: String, template: &'static str) {
        let node = graph.nodes.len();
        let blocker = template == "blocker_blank";
        self.rooms.push(AddedRoom {
            task: graph.task,
            node,
            edge: graph.edges.len(),
        });
        graph.nodes.push(RoomNode {
            id,
            template,
            name: if blocker { "" } else { "background" },
            entrance: false,
            entrance_weight: 1,
            exit_weight: 1,
        });
        graph.edges.push(if blocker {
            [parent, node]
        } else {
            [node, parent]
        });
    }

    fn place_layouts(
        &mut self,
        graph: &RoomGraph,
        layouts: &TaskLayouts,
        rng: &mut WorldRng,
    ) -> Result<()> {
        let source = graph.table_order();
        let mut candidates = Vec::with_capacity(source.len());
        for (fixed, names) in [
            (true, &layouts.set_pieces),
            (false, &layouts.random_set_pieces),
        ] {
            for &name in names {
                candidates.clone_from(&source);
                for end in (2..=source.len()).rev() {
                    candidates.swap(end - 1, rng.index(end)?);
                }
                let mut found = false;
                for &index in &candidates {
                    let node = &graph.nodes[index];
                    let site = node.site_data()?;
                    // TileGroupManager also treats walls and fake ground as impassable.
                    if node.entrance
                        || (fixed && crate::vanilla::map::impassable(site.tile))
                        || (!fixed && site.kind == BLANK)
                    {
                        continue;
                    }
                    self.placements.push(PlacedLayout {
                        task: graph.task,
                        node: index,
                        name,
                    });
                    found = true;
                    break;
                }
                if !found {
                    break;
                }
            }
        }
        Ok(())
    }
}

/// Graph:GetNodes(false) makes a fresh Lua table in the original table's slot order.
pub(super) fn copied_node_order(graph: &RoomGraph) -> Vec<usize> {
    let mut copy = LuaTable::new();
    for index in graph.table_order() {
        copy.insert_new(graph.nodes[index].id.as_str(), index);
    }
    copy.entries().map(|(_, index)| index).collect()
}

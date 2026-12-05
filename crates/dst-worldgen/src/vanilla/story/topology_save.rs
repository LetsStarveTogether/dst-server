//! The five fields written by Graph:SaveEncode before ocean layouts add their own nodes.
use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{
    CaveStory, ConnectedRegions, EncodedTopology, LuaTable, RegionStory, RoomGraph, RoomNode,
};
use crate::WorldValue;

use super::background_rules::{task_tags, template_tags};
use super::regions::RegionBridge;
use super::world::{saved_number, saved_value};
use crate::decode::world::{
    push_i64, push_u64, quoted, write_json_value, write_number, write_saved_f64,
};
use crate::vanilla::lua_number;

type Colour = [f64; 4];

pub(super) struct SavedTopologyNode {
    area: f64,
    colour: usize,
    cent: [f64; 2],
    poly_start: usize,
    poly_end: usize,
    tags_start: usize,
    tags_end: usize,
    kind: u8,
    x: f64,
    y: f64,
    is_ocean_island: bool,
}

pub(super) struct SavedTopology {
    colours: Vec<Colour>,
    edges: Vec<(usize, usize, usize)>,
    pub(super) ids: Vec<String>,
    nodes: Vec<SavedTopologyNode>,
    poly_points: Vec<[f64; 2]>,
    tags_pool: Vec<&'static str>,
    story_depths: Vec<i32>,
    overrides: Value,
}

impl SavedTopology {
    pub(super) fn into_world_value(self) -> WorldValue<'static> {
        let colours = WorldValue::array(self.colours.into_iter().map(|c| {
            WorldValue::named([
                ("a", saved_number(c[3])),
                ("b", saved_number(c[2])),
                ("g", saved_number(c[1])),
                ("r", saved_number(c[0])),
            ])
        }));
        let edges = WorldValue::array(self.edges.into_iter().map(|(c, n1, n2)| {
            WorldValue::named([
                ("c", WorldValue::Number(c as f64)),
                ("n1", WorldValue::Number(n1 as f64)),
                ("n2", WorldValue::Number(n2 as f64)),
            ])
        }));
        let ids = WorldValue::array(self.ids.into_iter().map(WorldValue::from));
        let poly_points = &self.poly_points;
        let tags_pool = &self.tags_pool;
        let nodes = WorldValue::array(self.nodes.into_iter().map(|node| {
            let cent = WorldValue::array([saved_number(node.cent[0]), saved_number(node.cent[1])]);
            let poly = WorldValue::array(poly_points[node.poly_start..node.poly_end].iter().map(
                |&[px, py]| WorldValue::array([WorldValue::Number(px), WorldValue::Number(py)]),
            ));
            let node_tags = &tags_pool[node.tags_start..node.tags_end];
            let tags = if node_tags.is_empty() {
                WorldValue::Table(BTreeMap::new())
            } else {
                WorldValue::array(node_tags.iter().map(|&tag| {
                    if tag == "Town" {
                        WorldValue::Number(1.0)
                    } else {
                        WorldValue::from(tag)
                    }
                }))
            };
            if node.is_ocean_island {
                WorldValue::named([
                    ("area", WorldValue::Number(node.area)),
                    ("c", WorldValue::Number(node.colour as f64)),
                    ("cent", cent),
                    ("neighbours", WorldValue::Table(BTreeMap::new())),
                    ("poly", poly),
                    ("tags", tags),
                    ("type", WorldValue::Number(f64::from(node.kind))),
                    ("validedges", WorldValue::Table(BTreeMap::new())),
                    ("x", WorldValue::Number(node.x)),
                    ("y", WorldValue::Number(node.y)),
                ])
            } else {
                WorldValue::named([
                    ("area", WorldValue::Number(node.area)),
                    ("c", WorldValue::Number(node.colour as f64)),
                    ("cent", cent),
                    ("poly", poly),
                    ("tags", tags),
                    ("type", WorldValue::Number(f64::from(node.kind))),
                    ("x", WorldValue::Number(node.x)),
                    ("y", WorldValue::Number(node.y)),
                ])
            }
        }));
        let story_depths = WorldValue::array(
            self.story_depths
                .into_iter()
                .map(|d| WorldValue::Number(f64::from(d))),
        );
        WorldValue::named([
            ("colours", colours),
            ("edges", edges),
            ("ids", ids),
            ("level_type", WorldValue::from("SURVIVAL")),
            ("nodes", nodes),
            ("overrides", saved_value(self.overrides)),
            ("story_depths", story_depths),
        ])
    }

    pub(super) fn write_lua(&self, out: &mut String, budget: &mut usize) -> Result<()> {
        let take = |budget: &mut usize, n: usize| -> Result<()> {
            *budget = budget
                .checked_sub(n)
                .context("native record exceeds the value limit")?;
            Ok(())
        };
        // topology table + colours/edges/ids/level_type/nodes/story_depths (overrides accounts for itself)
        take(budget, 7)?;

        out.push_str("{[\"colours\"]={");
        take(budget, self.colours.len() * 5)?;
        for (i, c) in self.colours.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            out.push_str("{[\"a\"]=");
            write_saved_f64(out, c[3])?;
            out.push_str(",[\"b\"]=");
            write_saved_f64(out, c[2])?;
            out.push_str(",[\"g\"]=");
            write_saved_f64(out, c[1])?;
            out.push_str(",[\"r\"]=");
            write_saved_f64(out, c[0])?;
            out.push('}');
        }

        out.push_str("},[\"edges\"]={");
        take(budget, self.edges.len() * 4)?;
        for (i, &(c, n1, n2)) in self.edges.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            out.push_str("{[\"c\"]=");
            push_u64(out, c as u64);
            out.push_str(",[\"n1\"]=");
            push_u64(out, n1 as u64);
            out.push_str(",[\"n2\"]=");
            push_u64(out, n2 as u64);
            out.push('}');
        }

        out.push_str("},[\"ids\"]={");
        take(budget, self.ids.len())?;
        for (i, id) in self.ids.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            quoted(out, id)?;
        }

        out.push_str("},[\"level_type\"]=\"SURVIVAL\",[\"nodes\"]={");
        for (i, node) in self.nodes.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            let poly = &self.poly_points[node.poly_start..node.poly_end];
            let tags = &self.tags_pool[node.tags_start..node.tags_end];
            let base = if node.is_ocean_island { 12 } else { 10 };
            take(budget, base + poly.len() * 3 + tags.len())?;
            out.push_str("{[\"area\"]=");
            write_number(out, node.area)?;
            out.push_str(",[\"c\"]=");
            push_u64(out, node.colour as u64);
            out.push_str(",[\"cent\"]={");
            write_saved_f64(out, node.cent[0])?;
            out.push(',');
            write_saved_f64(out, node.cent[1])?;
            if node.is_ocean_island {
                out.push_str("},[\"neighbours\"]={},[\"poly\"]={");
            } else {
                out.push_str("},[\"poly\"]={");
            }
            for (j, &[px, py]) in poly.iter().enumerate() {
                if j != 0 {
                    out.push(',');
                }
                out.push('{');
                write_number(out, px)?;
                out.push(',');
                write_number(out, py)?;
                out.push('}');
            }
            out.push_str("},[\"tags\"]={");
            for (j, &tag) in tags.iter().enumerate() {
                if j != 0 {
                    out.push(',');
                }
                if tag == "Town" {
                    out.push('1');
                } else {
                    quoted(out, tag)?;
                }
            }
            out.push_str("},[\"type\"]=");
            push_u64(out, u64::from(node.kind));
            if node.is_ocean_island {
                out.push_str(",[\"validedges\"]={},[\"x\"]=");
            } else {
                out.push_str(",[\"x\"]=");
            }
            write_number(out, node.x)?;
            out.push_str(",[\"y\"]=");
            write_number(out, node.y)?;
            out.push('}');
        }

        out.push_str("},[\"overrides\"]=");
        write_json_value(out, &self.overrides, 2, budget)?;

        out.push_str(",[\"story_depths\"]={");
        take(budget, self.story_depths.len())?;
        for (i, &d) in self.story_depths.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            push_i64(out, i64::from(d));
        }
        out.push_str("}}");
        Ok(())
    }
}

impl ConnectedRegions<'_> {
    /// Encode the measured nodes with the native graph's links, palette and task depths.
    /// Pass measurements from this same story. The result is the native pre-population table.
    pub fn saved_topology(&self, topology: &EncodedTopology<'_>) -> Result<Value> {
        saved_topology(
            topology,
            self.topology_graphs(),
            [&self.story.mainland, &self.story.lunar],
            &self.bridges,
        )
    }

    pub(super) fn saved_topology_data(
        &self,
        topology: &EncodedTopology<'_>,
        map_side: u32,
        ocean_islands: &[(String, [u32; 2], u32)],
        overrides: &Value,
    ) -> Result<SavedTopology> {
        saved_topology_data(
            topology,
            self.topology_graphs(),
            [&self.story.mainland, &self.story.lunar],
            &self.bridges,
            map_side,
            ocean_islands,
            overrides,
        )
    }
}

impl CaveStory {
    /// Encode the cave's measured nodes with its palette, directed links and task depths.
    pub fn saved_topology(&self, topology: &EncodedTopology<'_>) -> Result<Value> {
        saved_topology(topology, self.topology_graphs(), [&self.region], &[])
    }

    pub(super) fn saved_topology_data(
        &self,
        topology: &EncodedTopology<'_>,
        overrides: &Value,
    ) -> Result<SavedTopology> {
        saved_topology_data(
            topology,
            self.topology_graphs(),
            [&self.region],
            &[],
            topology.side,
            &[],
            overrides,
        )
    }
}

fn saved_topology<'a>(
    topology: &EncodedTopology<'_>,
    graphs: Vec<&'a RoomGraph>,
    regions: impl IntoIterator<Item = &'a RegionStory>,
    bridges: &'a [RegionBridge],
) -> Result<Value> {
    let mut rooms = HashMap::with_capacity(topology.nodes.len());
    for graph in &graphs {
        for room in &graph.nodes {
            rooms.insert(room.id.as_str(), graph.task);
        }
    }
    let indices: HashMap<_, _> = topology
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.id, i + 1))
        .collect();
    ensure!(
        rooms.len() == indices.len(),
        "measurements belong to a different story"
    );
    let mut exits = LuaTable::new();
    let mut depths = HashMap::new();
    for region in regions {
        depths.insert(region.links.starting_task, 0_i32);
        for (i, [from, to]) in region.links.edges.iter().enumerate() {
            let target = if to.starts_with("LOOP_BLANK_SUB ") {
                to
            } else {
                let task = rooms[to.as_str()];
                depths.insert(task, i as i32 + 1);
                task
            };
            exits.insert_new(
                format!("{}->{target}", rooms[from.as_str()]),
                [from.as_str(), to.as_str()],
            );
        }
    }
    for bridge in bridges {
        for [from, to] in &bridge.external_edges {
            exits.insert_new(
                format!("{}->{to}", rooms[from.as_str()]),
                [from.as_str(), to.as_str()],
            );
        }
    }

    let mut palette = Vec::new();
    let mut edges = Vec::new();
    let mut ids = Vec::with_capacity(indices.len());
    let mut nodes = Vec::with_capacity(indices.len());
    let mut story_depths = Vec::with_capacity(indices.len());
    let mut add_edge = |[from, to]: [&str; 2], colour| -> Result<()> {
        let n1 = indices
            .get(from)
            .with_context(|| format!("missing measured room {from}"))?;
        let n2 = indices
            .get(to)
            .with_context(|| format!("missing measured room {to}"))?;
        edges.push(json!({"n1": n1, "n2": n2, "c": colour}));
        Ok(())
    };
    // Exit edges belong to GAME_root, whose own node table is empty.
    for (_, ends) in exits.entries() {
        add_edge(ends, colour_index(&mut palette, [255.0, 0.0, 0.0, 255.0]))?;
    }
    for graph in graphs {
        let mut local = LuaTable::new();
        for (i, &ends) in graph.edges.iter().enumerate() {
            local.insert_new(format!("edge{i}"), ends);
        }
        for (_, [a, b]) in local.entries() {
            let colour = colour_index(&mut palette, task_colour(graph.task)?);
            add_edge([&graph.nodes[a].id, &graph.nodes[b].id], colour)?;
        }
        for index in graph.table_order() {
            let room = &graph.nodes[index];
            let measured = &topology.nodes[nodes.len()];
            ensure!(
                measured.id == room.id,
                "measurements belong to a different story"
            );
            let colour = colour_index(&mut palette, room.site_data()?.colour);
            nodes.push(json!({
                "x": measured.position[0], "y": measured.position[1],
                "cent": measured.centroid.map(lua_number), "poly": measured.polygon,
                "type": measured.kind, "c": colour, "area": measured.area,
                "tags": saved_tags(graph, room)?,
            }));
            ids.push(Value::from(measured.id));
            story_depths.push(Value::from(depths.get(graph.task).copied().unwrap_or(-1)));
        }
    }
    let colours: Vec<_> = palette
        .into_iter()
        .map(|c| {
            let [r, g, b, a] = c.map(lua_number);
            json!({"r": r, "g": g, "b": b, "a": a})
        })
        .collect();
    Ok(Value::Object(
        [
            ("colours", colours),
            ("edges", edges),
            ("ids", ids),
            ("nodes", nodes),
            ("story_depths", story_depths),
        ]
        .into_iter()
        .map(|(key, values)| (key.to_owned(), Value::Array(values)))
        .collect(),
    ))
}

fn saved_topology_data<'a>(
    topology: &EncodedTopology<'_>,
    graphs: Vec<&'a RoomGraph>,
    regions: impl IntoIterator<Item = &'a RegionStory>,
    bridges: &'a [RegionBridge],
    map_side: u32,
    ocean_islands: &[(String, [u32; 2], u32)],
    overrides: &Value,
) -> Result<SavedTopology> {
    let mut rooms = HashMap::with_capacity(topology.nodes.len());
    for graph in &graphs {
        for room in &graph.nodes {
            rooms.insert(room.id.as_str(), graph.task);
        }
    }
    let indices: HashMap<_, _> = topology
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.id, i + 1))
        .collect();
    ensure!(
        rooms.len() == indices.len(),
        "measurements belong to a different story"
    );
    let mut exits = LuaTable::new();
    let mut depths = HashMap::new();
    for region in regions {
        depths.insert(region.links.starting_task, 0_i32);
        for (i, [from, to]) in region.links.edges.iter().enumerate() {
            let target = if to.starts_with("LOOP_BLANK_SUB ") {
                to
            } else {
                let task = rooms[to.as_str()];
                depths.insert(task, i as i32 + 1);
                task
            };
            exits.insert_new(
                format!("{}->{target}", rooms[from.as_str()]),
                [from.as_str(), to.as_str()],
            );
        }
    }
    for bridge in bridges {
        for [from, to] in &bridge.external_edges {
            exits.insert_new(
                format!("{}->{to}", rooms[from.as_str()]),
                [from.as_str(), to.as_str()],
            );
        }
    }

    let mut palette = Vec::new();
    let mut edges = Vec::new();
    let total_nodes = indices.len() + ocean_islands.len();
    let mut ids = Vec::with_capacity(total_nodes);
    let mut nodes = Vec::with_capacity(total_nodes);
    let mut poly_points = Vec::with_capacity(total_nodes * 7 + ocean_islands.len() * 4);
    let mut tags_pool = Vec::with_capacity(total_nodes * 3 + ocean_islands.len() * 4);
    let mut story_depths = Vec::with_capacity(total_nodes);
    let mut add_edge = |[from, to]: [&str; 2], colour| -> Result<()> {
        let n1 = *indices
            .get(from)
            .with_context(|| format!("missing measured room {from}"))?;
        let n2 = *indices
            .get(to)
            .with_context(|| format!("missing measured room {to}"))?;
        edges.push((colour, n1, n2));
        Ok(())
    };
    for (_, ends) in exits.entries() {
        add_edge(ends, colour_index(&mut palette, [255.0, 0.0, 0.0, 255.0]))?;
    }
    for graph in graphs {
        let mut local = LuaTable::new();
        for (i, &ends) in graph.edges.iter().enumerate() {
            local.insert_new(format!("edge{i}"), ends);
        }
        for (_, [a, b]) in local.entries() {
            let colour = colour_index(&mut palette, task_colour(graph.task)?);
            add_edge([&graph.nodes[a].id, &graph.nodes[b].id], colour)?;
        }
        for index in graph.table_order() {
            let room = &graph.nodes[index];
            let measured = &topology.nodes[nodes.len()];
            ensure!(
                measured.id == room.id,
                "measurements belong to a different story"
            );
            let colour = colour_index(&mut palette, room.site_data()?.colour);
            let poly_start = poly_points.len();
            poly_points.extend(
                measured
                    .polygon
                    .iter()
                    .map(|&[px, py]| [f64::from(px), f64::from(py)]),
            );
            let poly_end = poly_points.len();
            let tags_start = tags_pool.len();
            collect_tags_into(graph, room, &mut tags_pool)?;
            let tags_end = tags_pool.len();
            nodes.push(SavedTopologyNode {
                area: f64::from(measured.area),
                colour,
                cent: measured.centroid,
                poly_start,
                poly_end,
                tags_start,
                tags_end,
                kind: measured.kind,
                x: f64::from(measured.position[0]),
                y: f64::from(measured.position[1]),
                is_ocean_island: false,
            });
            ids.push(measured.id.to_owned());
            story_depths.push(depths.get(graph.task).copied().unwrap_or(-1));
        }
    }
    for (id, origin, size) in ocean_islands {
        let [left, top] = origin.map(|v| v as i32 * 4 - map_side as i32 * 2);
        let world_side = (*size * 4) as i32;
        let x = f64::from(left + world_side / 2);
        let y = f64::from(top + world_side / 2);
        let left_f = f64::from(left);
        let top_f = f64::from(top);
        let right_f = f64::from(left + world_side);
        let bottom_f = f64::from(top + world_side);
        let poly_start = poly_points.len();
        poly_points.extend_from_slice(&[
            [left_f, top_f],
            [right_f, top_f],
            [right_f, bottom_f],
            [left_f, bottom_f],
        ]);
        let poly_end = poly_points.len();
        let tags_start = tags_pool.len();
        tags_pool.extend_from_slice(&["RoadPoison", "nohunt", "nohasslers", "not_mainland"]);
        let tags_end = tags_pool.len();
        nodes.push(SavedTopologyNode {
            area: f64::from(world_side * world_side),
            colour: 1,
            cent: [x, y],
            poly_start,
            poly_end,
            tags_start,
            tags_end,
            kind: 0,
            x,
            y,
            is_ocean_island: true,
        });
        ids.push(id.clone());
        story_depths.push(0);
    }
    Ok(SavedTopology {
        colours: palette,
        edges,
        ids,
        nodes,
        poly_points,
        tags_pool,
        story_depths,
        overrides: overrides.clone(),
    })
}

fn colour_index(palette: &mut Vec<Colour>, colour: Colour) -> usize {
    if let Some(index) = palette.iter().position(|&old| old == colour) {
        return index + 1;
    }
    palette.push(colour);
    palette.len()
}

// map/tasks/dst_tasks_forestworld.lua, moonisland_tasks.lua and Story's synthetic task graphs.
fn task_colour(task: &str) -> Result<Colour> {
    let [r, g, b] = match task {
        "Frogs and bugs" | "Magic meadow" | "Make a pick" | "The hunters" => [0.0, 1.0, 0.0],
        "Dig that rock" => [0.0, 0.0, 1.0],
        "Great Plains" => [0.0, 1.0, 1.0],
        "Squeltch" => [0.05, 0.05, 0.05],
        "Beeeees!" => [0.0, 1.0, 0.3],
        "Mole Colony Rocks" | "Speak to the king" | "Speak to the king classic" => [1.0, 1.0, 0.0],
        "Forest hunters" | "Mole Colony Deciduous" => [0.15, 0.5, 0.05],
        "For a nice walk" => [1.0, 0.0, 1.0],
        "Badlands" => [1.0, 0.6, 1.0],
        "Lightning Bluff" | "MoonIsland_Mine" => [0.05, 0.5, 0.05],
        "Befriend the pigs" => [1.0, 0.0, 0.0],
        "Kill the spiders" => [0.25, 0.4, 0.06],
        "Killer bees!" => [1.0, 0.1, 0.1],
        "Make a Beehat" => [1.0, 1.0, 0.5],
        "MooseBreedingTask" => [1.0, 0.7, 1.0],
        "MoonIsland_Baths"
        | "MoonIsland_Beach"
        | "MoonIsland_Forest"
        | "MoonIsland_IslandShards" => [0.6, 0.6, 0.0],
        "REGION_LINK_1" | "REGION_LINK_2" | "LOOP_BLANK1" | "LOOP_BLANK2" => [0.0; 3],
        _ => {
            return super::cave_rules::colour(task)
                .with_context(|| format!("unknown task colour {task}"));
        }
    };
    Ok([r, g, b, 1.0])
}

fn saved_tags(graph: &RoomGraph, room: &RoomNode) -> Result<Value> {
    let tags = collect_tags(graph, room)?;
    if tags.is_empty() {
        // ArrayUnion always creates a Lua table. The snapshot reader preserves {} as an object.
        return Ok(json!({}));
    }
    Ok(Value::Array(
        tags.into_iter()
            .map(|tag| if tag == "Town" { 1.into() } else { tag.into() })
            .collect(),
    ))
}

fn collect_tags_into<'a>(
    graph: &'a RoomGraph,
    room: &'a RoomNode,
    out: &mut Vec<&'static str>,
) -> Result<()> {
    let start = out.len();
    let append_room_tags = |out: &mut Vec<&'static str>, room: &RoomNode| {
        for &tag in template_tags(room.template) {
            if !out[start..].contains(&tag) {
                out.push(tag);
            }
        }
        for &tag in task_tags(graph.task) {
            if !out[start..].contains(&tag) {
                out.push(tag);
            }
        }
    };
    if room.id == "START" {
        let neighbor = graph
            .edges
            .iter()
            .find(|[a, _]| graph.nodes[*a].id == "START")
            .context("START has no starting-room edge")?[1];
        append_room_tags(out, &graph.nodes[neighbor]);
        // _AddPlayerStartNode unions the neighbor's computed tags with the chosen room's raw tags.
        let raw: &[&'static str] = match room.template {
            "Clearing" => &[
                "ExitPiece",
                "Chester_Eyebone",
                "StagehandGarden",
                "Balatro_Spawner",
            ],
            "SinkholeForest" | "SinkholeCopses" | "SinkholeOasis" | "GrasslandSinkhole"
            | "GreenMushSinkhole" | "GreenMushRabbits" => &["Hutch_Fishbowl"],
            _ => &[],
        };
        for &tag in raw {
            if !out[start..].contains(&tag) {
                out.push(tag);
            }
        }
    } else {
        append_room_tags(out, room);
    }
    Ok(())
}

fn collect_tags<'a>(graph: &'a RoomGraph, room: &'a RoomNode) -> Result<Vec<&'static str>> {
    let mut tags = Vec::new();
    collect_tags_into(graph, room, &mut tags)?;
    Ok(tags)
}

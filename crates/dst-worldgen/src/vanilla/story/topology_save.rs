//! The five fields written by Graph:SaveEncode before ocean layouts add their own nodes.
use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{
    CaveStory, ConnectedRegions, EncodedTopology, LuaTable, RegionStory, RoomGraph, RoomNode,
};

use super::background_rules::{task_tags, template_tags};
use super::regions::RegionBridge;
use crate::vanilla::lua_number;

type Colour = [f64; 4];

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
}

impl CaveStory {
    /// Encode the cave's measured nodes with its palette, directed links and task depths.
    pub fn saved_topology(&self, topology: &EncodedTopology<'_>) -> Result<Value> {
        saved_topology(topology, self.topology_graphs(), [&self.region], &[])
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
    let tags_for = |room: &RoomNode| {
        let mut tags = template_tags(room.template).to_vec();
        append_tags(&mut tags, task_tags(graph.task));
        tags
    };
    let tags = if room.id == "START" {
        let neighbor = graph
            .edges
            .iter()
            .find(|[a, _]| graph.nodes[*a].id == "START")
            .context("START has no starting-room edge")?[1];
        let mut tags = tags_for(&graph.nodes[neighbor]);
        // _AddPlayerStartNode unions the neighbor's computed tags with the chosen room's raw tags.
        let raw: &[&str] = match room.template {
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
        append_tags(&mut tags, raw);
        tags
    } else {
        tags_for(room)
    };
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

fn append_tags<'a>(tags: &mut Vec<&'a str>, extra: &'a [&'a str]) {
    for tag in extra {
        if !tags.contains(tag) {
            tags.push(tag);
        }
    }
}

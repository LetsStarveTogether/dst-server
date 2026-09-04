//! Graph:SaveEncode and the static island nodes added during ocean population.
use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};

use super::{
    CaveStory, ConnectedRegions, EncodedTopology, GroundPlacement, LuaTable, RegionStory,
    RoomGraph, RoomNode,
    background_rules::{task_tags, template_tags},
    regions::RegionBridge,
    terrain::{Story, Terrain},
    world::{saved_array, saved_value},
};
use crate::decode::world::{
    lua_number, push_i64, push_u64, quoted, saved_f64, take_budget, write_json_value,
    write_saved_f64,
};

type Colour = [f64; 4];
const CHANNELS: [&str; 4] = ["r", "g", "b", "a"];

fn json_number(value: f64, complete: bool) -> Result<Value> {
    lua_number(if complete { saved_f64(value) } else { value })
}

fn json_array(values: Vec<Value>, complete: bool) -> Value {
    if complete {
        saved_array(values)
    } else {
        Value::Array(values)
    }
}

#[cfg_attr(test, derive(Clone))]
struct SavedTopologyNode {
    area: u32,
    colour: usize,
    cent: [f64; 2],
    poly_start: usize,
    poly_end: usize,
    tags_start: usize,
    tags_end: usize,
    kind: u8,
    x: i32,
    y: i32,
    is_ocean_island: bool,
}

#[cfg_attr(test, derive(Clone))]
pub(super) struct SavedTopology {
    colours: Vec<Colour>,
    edges: Vec<(usize, usize, usize)>,
    pub(super) ids: Vec<String>,
    nodes: Vec<SavedTopologyNode>,
    poly_points: Vec<[i32; 2]>,
    tags_pool: Vec<&'static str>,
    story_depths: Vec<i32>,
    overrides: Value,
}

impl SavedTopologyNode {
    fn island(
        map_side: u32,
        origin: [u32; 2],
        size: u32,
        poly_points: &mut Vec<[i32; 2]>,
        tags_pool: &mut Vec<&'static str>,
    ) -> Self {
        let [left, top] = origin.map(|v| v as i32 * 4 - map_side as i32 * 2);
        let side = (size * 4) as i32;
        let x = left + side / 2;
        let y = top + side / 2;
        let right = left + side;
        let bottom = top + side;
        let poly_start = poly_points.len();
        poly_points.extend([[left, top], [right, top], [right, bottom], [left, bottom]]);
        let tags_start = tags_pool.len();
        tags_pool.extend(["RoadPoison", "nohunt", "nohasslers", "not_mainland"]);
        Self {
            area: (size * 4).pow(2),
            colour: 1,
            cent: [f64::from(x), f64::from(y)],
            poly_start,
            poly_end: poly_points.len(),
            tags_start,
            tags_end: tags_pool.len(),
            kind: 0,
            x,
            y,
            is_ocean_island: true,
        }
    }

    fn island_fields(&self) -> &'static [&'static str] {
        if self.is_ocean_island {
            &["neighbours", "validedges"]
        } else {
            &[]
        }
    }

    fn into_json(
        self,
        poly_points: &[[i32; 2]],
        tags_pool: &[&str],
        complete: bool,
    ) -> Result<Value> {
        let [cx, cy] = self.cent.map(|v| json_number(v, complete));
        let tags = tags_pool[self.tags_start..self.tags_end]
            .iter()
            .map(|&tag| {
                if tag == "Town" {
                    Value::from(1)
                } else {
                    tag.into()
                }
            })
            .collect();
        let poly = poly_points[self.poly_start..self.poly_end]
            .iter()
            .copied()
            .map(Value::from)
            .collect();
        let mut value = Value::from_iter([
            ("area", self.area.into()),
            ("c", self.colour.into()),
            ("cent", [cx?, cy?].into()),
            ("poly", json_array(poly, complete)),
            ("tags", saved_array(tags)),
            ("type", self.kind.into()),
            ("x", self.x.into()),
            ("y", self.y.into()),
        ]);
        for &name in self.island_fields() {
            value[name] = json!({});
        }
        Ok(value)
    }
}

impl GroundPlacement {
    pub(in crate::vanilla) fn add_ocean_island(
        &mut self,
        side: u32,
        id: String,
        origin: [u32; 2],
        size: u32,
    ) -> Result<u16> {
        // AddSquareTopology counts every story node, including loop connectors without tile IDs.
        let index = u16::try_from(self.node_names.len() + 1)?;
        if let Some(topology) = &mut self.topology {
            let mut points = Vec::new();
            let mut tags = Vec::new();
            let node = SavedTopologyNode::island(side, origin, size, &mut points, &mut tags);
            for (key, value) in [
                ("ids", Value::from(id.as_str())),
                ("story_depths", Value::from(0)),
                ("nodes", node.into_json(&points, &tags, false)?),
            ] {
                topology[key]
                    .as_array_mut()
                    .context("incomplete story topology")?
                    .push(value);
            }
        } else {
            self.ocean_islands.push((origin, size));
        }
        self.node_names.push(id);
        Ok(index)
    }
}

impl SavedTopology {
    pub(super) fn into_json(self, complete: bool) -> Result<Value> {
        let mut colours = Vec::with_capacity(self.colours.len());
        for colour in self.colours {
            let mut fields = Map::new();
            for (name, value) in CHANNELS.into_iter().zip(colour) {
                fields.insert(name.into(), json_number(value, complete)?);
            }
            colours.push(Value::Object(fields));
        }
        let edges = self
            .edges
            .into_iter()
            .map(|(c, n1, n2)| Value::from_iter([("c", c), ("n1", n1), ("n2", n2)]))
            .collect();
        let ids = self.ids.into_iter().map(Value::from).collect();
        let mut nodes = Vec::with_capacity(self.nodes.len());
        for node in self.nodes {
            nodes.push(node.into_json(&self.poly_points, &self.tags_pool, complete)?);
        }
        let story_depths = self.story_depths.into_iter().map(Value::from).collect();
        let mut topology = Value::from_iter([
            ("colours", json_array(colours, complete)),
            ("edges", json_array(edges, complete)),
            ("ids", json_array(ids, complete)),
            ("nodes", json_array(nodes, complete)),
            ("story_depths", json_array(story_depths, complete)),
        ]);
        if complete {
            topology["level_type"] = "SURVIVAL".into();
            topology["overrides"] = saved_value(self.overrides).json_table()?;
        }
        Ok(topology)
    }

    pub(super) fn write_lua(&self, out: &mut String, budget: &mut usize) -> Result<()> {
        // topology table + colours/edges/ids/level_type/nodes/story_depths (overrides accounts for itself)
        take_budget(budget, 7)?;

        out.push_str("{[\"colours\"]={");
        take_budget(budget, self.colours.len() * 5)?;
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
        take_budget(budget, self.edges.len() * 4)?;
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
        take_budget(budget, self.ids.len())?;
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
            // Count the node table, its fields and both centroid coordinates.
            let fields = 8 + node.island_fields().len();
            take_budget(budget, 1 + fields + 2 + poly.len() * 3 + tags.len())?;
            out.push_str("{[\"area\"]=");
            push_u64(out, u64::from(node.area));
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
                push_i64(out, i64::from(px));
                out.push(',');
                push_i64(out, i64::from(py));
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
            push_i64(out, i64::from(node.x));
            out.push_str(",[\"y\"]=");
            push_i64(out, i64::from(node.y));
            out.push('}');
        }

        out.push_str("},[\"overrides\"]=");
        write_json_value(out, &self.overrides, 2, budget)?;

        out.push_str(",[\"story_depths\"]={");
        take_budget(budget, self.story_depths.len())?;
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
        Story::Forest(self).saved_topology(&self.topology_graphs(), topology)
    }
}

impl CaveStory {
    /// Encode the cave's measured nodes with its palette, directed links and task depths.
    pub fn saved_topology(&self, topology: &EncodedTopology<'_>) -> Result<Value> {
        Story::Cave(self).saved_topology(&self.topology_graphs(), topology)
    }
}

impl Story<'_> {
    fn saved_topology(
        &self,
        graphs: &[&RoomGraph],
        topology: &EncodedTopology<'_>,
    ) -> Result<Value> {
        saved_topology_data(
            self,
            graphs,
            topology,
            topology.node_names(),
            &[],
            &Value::Null,
        )?
        .into_json(false)
    }
}

impl Terrain<'_> {
    pub(super) fn saved_topology(&self, topology: &EncodedTopology<'_>) -> Result<Value> {
        self.story.saved_topology(self.topology_graphs(), topology)
    }
}

pub(super) fn saved_topology_data(
    story: &Story<'_>,
    graphs: &[&RoomGraph],
    topology: &EncodedTopology<'_>,
    ids: Vec<String>,
    ocean_islands: &[([u32; 2], u32)],
    overrides: &Value,
) -> Result<SavedTopology> {
    let (regions, bridges): (&[&RegionStory], &[RegionBridge]) = match story {
        Story::Forest(connected) => (
            &[&connected.story.mainland, &connected.story.lunar],
            &connected.bridges,
        ),
        Story::Cave(story) => (&[&story.region], &[]),
    };
    let mut rooms = HashMap::with_capacity(topology.nodes.len());
    for graph in graphs {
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
        rooms.len() == indices.len() && indices.len() == topology.nodes.len(),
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
    debug_assert_eq!(ids.len(), total_nodes);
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
            poly_points.extend_from_slice(&measured.polygon);
            let poly_end = poly_points.len();
            let tags_start = tags_pool.len();
            collect_tags_into(graph, room, &mut tags_pool)?;
            let tags_end = tags_pool.len();
            nodes.push(SavedTopologyNode {
                area: measured.area,
                colour,
                cent: measured.centroid,
                poly_start,
                poly_end,
                tags_start,
                tags_end,
                kind: measured.kind,
                x: measured.position[0],
                y: measured.position[1],
                is_ocean_island: false,
            });
            story_depths.push(depths.get(graph.task).copied().unwrap_or(-1));
        }
    }
    for (origin, size) in ocean_islands {
        nodes.push(SavedTopologyNode::island(
            topology.side,
            *origin,
            *size,
            &mut poly_points,
            &mut tags_pool,
        ));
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

#[test]
fn duplicate_measurements_cannot_extend_the_saved_room_list() -> Result<()> {
    let story = super::surface_story(12346)?;
    let connected = story.connect_regions()?;
    let terrain = Terrain::new(&connected, &connected.terrain_frame()?)?;
    let mut measured = terrain.topology();
    measured.nodes.push(measured.nodes[0].clone());
    assert!(connected.saved_topology(&measured).is_err());
    Ok(())
}

#[test]
fn complete_projection_preserves_record_numbers_and_empty_tables() -> Result<()> {
    use crate::decode::world::{MAX_WORLD_VALUES, write_value};
    use crate::{GeneratedWorld, Layer, MapFields, WorldKey, WorldValue, decode_world};

    let story = super::surface_story(12346)?;
    let connected = story.connect_regions()?;
    let terrain = Terrain::new(&connected, &connected.terrain_frame()?)?;
    let mut measured = terrain.topology();
    measured.nodes[0].polygon.clear();
    measured.nodes[0].centroid = [1.0 / 3.0, -0.0];
    let overrides = json!({"nested": [[], 1.0, 1.0 / 7.0]});
    let mut ground = measured.take_ground(Vec::new(), None);
    ground.add_ocean_island(measured.side, "island".into(), [10, 10], 3)?;
    let mut topology = saved_topology_data(
        &terrain.story,
        terrain.topology_graphs(),
        &measured,
        ground.node_names,
        &ground.ocean_islands,
        &overrides,
    )?;
    topology.edges.clear();
    let early = topology.clone().into_json(false)?;
    assert_eq!(early["nodes"][0]["cent"], json!([1.0 / 3.0, 0]));
    assert_eq!(early["nodes"][0]["poly"], json!([]));
    assert_eq!(early["edges"], json!([]));
    let fields = MapFields {
        topology: true,
        ..Default::default()
    };
    for component in [1e19, 1.234567890123456e19, 1.0 / 9.0] {
        topology.colours[0][0] = component;
        let mut direct = String::new();
        let mut via_records = String::new();
        let mut budget = MAX_WORLD_VALUES;
        let mut remaining = budget;
        topology.write_lua(&mut direct, &mut budget)?;
        let save = format!(
            r#"return {{
                map={{prefab="forest",width=1,height=1,tiles="VlJTTgABAAAAAQA=",topology={direct}}},
                meta={{session_identifier="0000000000000000"}},world_network={{}},ents={{}}
            }}"#
        );
        let records = GeneratedWorld::from_bytes(save.as_bytes())?;
        let WorldValue::Table(map) = &records.fields["map"] else {
            unreachable!()
        };
        let record = &map[&WorldKey::Name("topology".into())];
        write_value(&mut via_records, record, 1, &mut remaining)?;
        assert_eq!(budget, remaining);
        assert_eq!(direct, via_records);
        let complete = topology.clone().into_json(true)?;
        assert_eq!(complete["nodes"][0]["poly"], json!({}));
        assert_eq!(complete["edges"], json!({}));
        assert_eq!(complete["overrides"]["nested"][0], json!({}));
        assert_eq!(
            decode_world(save.as_bytes(), &fields)?.topology,
            Layer::Present(complete)
        );
    }
    for invalid in [f64::NAN, 1e20] {
        topology.nodes[0].cent[0] = invalid;
        assert!(topology.clone().into_json(false).is_err());
        assert!(topology.clone().into_json(true).is_err());
        let mut budget = MAX_WORLD_VALUES;
        assert!(topology.write_lua(&mut String::new(), &mut budget).is_err());
    }
    Ok(())
}

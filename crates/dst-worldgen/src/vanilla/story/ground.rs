use std::collections::HashMap;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{
    CaveStory, ConnectedRegions, EncodedTopology, LayoutRule, PrefabSwaps, SurfaceTerrain,
    TerrainStage, TileFrame, WorldRng,
    terrain::{self, Terrain},
};
use crate::vanilla::geometry::reservation::{self, Reservation};
use crate::vanilla::placement::{LayoutEntity, PreparedLayout, prepare_layout};

/// A static layout attempted during `Graph:ConvertGround`, in native room traversal order.
#[derive(Debug, Clone, Serialize)]
pub struct GroundLayout {
    pub room: String,
    pub layout: &'static str,
    /// Lower left tile of the reserved square. A failed placement has no origin.
    pub origin: Option<[i32; 2]>,
    pub entities: Vec<GroundEntity>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GroundPlacement {
    /// Room names in the order written by Graph:SaveEncode, including synthetic loop rooms.
    pub node_names: Vec<String>,
    /// The native node id layer created before ground layout placement.
    pub node_id_tiles: Vec<u16>,
    pub layouts: Vec<GroundLayout>,
    /// Full native topology when requested by the map projection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topology: Option<Value>,
    /// Deferred ocean static islands when full topology is built only after validation succeeds.
    #[serde(skip)]
    pub(in crate::vanilla) ocean_islands: Vec<(String, [u32; 2], u32)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GroundEntity {
    pub prefab: &'static str,
    pub x: f64,
    pub z: f64,
    #[serde(flatten)]
    pub properties: Map<String, Value>,
}

impl GroundEntity {
    /// Save a positioned layout object using the game callbacks' coordinate precision and fields.
    pub(in crate::vanilla) fn from_layout(entity: &LayoutEntity, world: [f64; 2]) -> Self {
        let [x, z] = world.map(super::hundredths);
        let properties = entity
            .properties
            .iter()
            .filter(|(k, _)| matches!(k.as_str(), "data" | "id" | "scenario" | "skinname"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Self {
            prefab: entity.prefab,
            x,
            z,
            properties,
        }
    }
}

/// Place up to `limit` layouts of the first small, roadless surface attempt.
/// An unsupported layout stops the generation at its actual position in the sequence.
pub fn surface_ground_layouts(seed: u32, limit: usize) -> Result<Vec<GroundLayout>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    terrain::with_terrain(seed, |connected, frame, terrain, rng| {
        let mut map = terrain.bake(seed, TerrainStage::Connected, rng);
        Ok(place(connected, frame, terrain, &mut map, rng, limit, false)?.layouts)
    })
}

pub(super) fn place(
    connected: &ConnectedRegions<'_>,
    frame: &TileFrame<'_>,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
    limit: usize,
    want_topology: bool,
) -> Result<GroundPlacement> {
    let (ground, _) = place_measured(connected, frame, terrain, map, rng, limit, want_topology)?;
    Ok(ground)
}

pub(super) fn place_measured<'a>(
    connected: &'a ConnectedRegions<'a>,
    frame: &TileFrame<'_>,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
    limit: usize,
    want_topology: bool,
) -> Result<(GroundPlacement, EncodedTopology<'a>)> {
    let mut topology = connected.topology_from_terrain(frame, terrain)?;
    topology.validate_areas()?;
    let saved = want_topology
        .then(|| connected.saved_topology(&topology))
        .transpose()?;
    let layouts = place_layouts(
        connected.ground_layout_rules(),
        &connected.story.prefab_swaps,
        &topology,
        terrain,
        map,
        rng,
        limit,
    )?;
    let node_names = topology.nodes.iter().map(|n| n.id.to_owned()).collect();
    let node_id_tiles = std::mem::take(&mut topology.node_id_tiles);
    Ok((
        GroundPlacement {
            node_names,
            node_id_tiles,
            topology: saved,
            ocean_islands: Vec::new(),
            layouts,
        },
        topology,
    ))
}

/// Runs after the cave's maze layouts. Standard cave tasks have no OneshotWormhole blockers
/// for GlobalPrePopulate to place before this call.
pub(super) fn place_cave(
    story: &CaveStory,
    topology: &EncodedTopology<'_>,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
) -> Result<Vec<GroundLayout>> {
    place_layouts(
        story.ground_layout_rules(),
        &story.prefab_swaps,
        topology,
        terrain,
        map,
        rng,
        usize::MAX,
    )
}

fn place_layouts(
    rules: Vec<LayoutRule<'_>>,
    swaps: &PrefabSwaps,
    topology: &EncodedTopology<'_>,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
    limit: usize,
) -> Result<Vec<GroundLayout>> {
    let areas: HashMap<_, _> = topology
        .nodes
        .iter()
        .map(|node| (node.id, node.area))
        .collect();
    let site_tiles = terrain.site_tiles();
    let mut placed = Vec::new();
    for rule in rules {
        let index = terrain.site_indices[rule.room];
        let site = &terrain.sites[index];
        let cached = site_tiles.get(index);
        for _ in 0..rule.count(areas[rule.room], rng)? {
            let layout = prepare_layout(rule.layout, swaps, rng)
                .with_context(|| format!("placing {} in {}", rule.layout, rule.room))?;
            let request = Reservation {
                radius: layout.radius() as f32,
                start_mask: layout.start_mask,
                fill_mask: layout.fill_mask,
                centered: layout.layout_position == 1,
                ground: &layout.tiles,
            };
            let origin = reservation::reserve_space_cached(
                map.side,
                &mut map.tiles,
                &mut map.tiledata,
                site.position,
                cached,
                request,
                || rng.next_word(),
            );
            let entities = origin
                .map(|p| add_layout_entities(map, &layout, p))
                .unwrap_or_default();
            placed.push(GroundLayout {
                room: rule.room.to_owned(),
                layout: layout.name,
                origin,
                entities,
            });
            if placed.len() == limit {
                return Ok(placed);
            }
        }
    }
    Ok(placed)
}

fn add_layout_entities(
    map: &mut SurfaceTerrain,
    layout: &PreparedLayout,
    origin: [i32; 2],
) -> Vec<GroundEntity> {
    let mut spawned = Vec::new();
    for entity in &layout.entities {
        let position = layout.tile_position(origin, entity);
        let Some(world) = map.reserve_entity(position) else {
            continue;
        };
        spawned.push(GroundEntity::from_layout(entity, world));
    }
    spawned
}

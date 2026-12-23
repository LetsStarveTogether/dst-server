use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{
    CaveStory, ConnectedRegions, DEFAULT_SURFACE, EncodedTopology, LayoutRule, PrefabSwaps,
    SurfaceRoads, SurfaceTerrain, WorldRng,
    terrain::{self, Terrain},
};
use crate::vanilla::SurfaceRoadSetting;
use crate::vanilla::geometry::reservation::{self, Reservation};
use crate::vanilla::placement::{LayoutEntity, PreparedLayout, prepare_layout};

#[derive(Debug, Clone, Copy, Serialize)]
pub struct LayoutSite {
    /// Lower left tile of the reservation.
    pub tile: [i32; 2],
    /// World position at zero layout offset.
    pub position: crate::Point,
}

/// A static layout attempted during `Graph:ConvertGround`, in native room traversal order.
#[derive(Debug, Clone, Serialize)]
pub struct GroundLayout {
    pub room: String,
    pub layout: &'static str,
    pub site: Option<LayoutSite>,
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
    #[serde(skip)]
    pub(in crate::vanilla) hermit_island: Option<[f64; 2]>,
    /// Deferred ocean static islands when full topology is built only after validation succeeds.
    #[serde(skip)]
    pub(in crate::vanilla) ocean_islands: Vec<([u32; 2], u32)>,
}

impl EncodedTopology<'_> {
    pub(super) fn node_names(&self) -> Vec<String> {
        self.nodes.iter().map(|node| node.id.to_owned()).collect()
    }

    pub(super) fn take_ground(
        &mut self,
        layouts: Vec<GroundLayout>,
        topology: Option<Value>,
    ) -> GroundPlacement {
        GroundPlacement {
            node_names: self.node_names(),
            node_id_tiles: std::mem::take(&mut self.node_id_tiles),
            hermit_island: None,
            ocean_islands: Vec::new(),
            layouts,
            topology,
        }
    }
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

/// Place up to `limit` layouts of the first default forest attempt.
/// An unsupported layout stops the generation at its actual position in the sequence.
pub fn surface_ground_layouts(seed: u32, limit: usize) -> Result<Vec<GroundLayout>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    terrain::with_terrain(
        seed,
        &DEFAULT_SURFACE,
        &|| Ok(()),
        |connected, _, terrain, rng| {
            let mut map = terrain.bake(seed, rng);
            let (ground, ..) = place(connected, terrain, &mut map, rng, limit, false)?;
            Ok(ground.layouts)
        },
    )
}

pub(super) fn place<'a>(
    connected: &ConnectedRegions<'_>,
    terrain: &Terrain<'a>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
    limit: usize,
    want_topology: bool,
) -> Result<(GroundPlacement, EncodedTopology<'a>, Option<SurfaceRoads>)> {
    let roads =
        (connected.story.roads == SurfaceRoadSetting::Default).then(|| terrain.roads(map.side));
    if let Some(roads) = &roads {
        roads.paint(map);
    }
    let mut topology = terrain.topology();
    topology.validate_areas()?;
    let saved = want_topology
        .then(|| terrain.saved_topology(&topology))
        .transpose()?;
    let layouts = place_layouts(
        connected.layout_rules(terrain.topology_graphs()),
        &connected.story.prefab_swaps,
        terrain,
        map,
        rng,
        limit,
    )?;
    Ok((topology.take_ground(layouts, saved), topology, roads))
}

/// Runs after the cave's maze layouts. Standard cave tasks have no OneshotWormhole blockers
/// for GlobalPrePopulate to place before this call.
pub(super) fn place_cave(
    story: &CaveStory,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
) -> Result<Vec<GroundLayout>> {
    place_layouts(
        story.layout_rules(terrain.topology_graphs()),
        &story.prefab_swaps,
        terrain,
        map,
        rng,
        usize::MAX,
    )
}

fn place_layouts(
    rules: Vec<LayoutRule<'_>>,
    swaps: &PrefabSwaps,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
    limit: usize,
) -> Result<Vec<GroundLayout>> {
    let site_tiles = terrain.site_tiles();
    let mut placed = Vec::new();
    for rule in rules {
        let index = terrain.site_indices[rule.room];
        let site = &terrain.sites[index];
        let cached = site_tiles.get(index);
        for _ in 0..rule.count(cached.len(), rng) {
            let layout = prepare_layout(rule.layout, swaps, rng)
                .with_context(|| format!("placing {} in {}", rule.layout, rule.room))?;
            let request = Reservation {
                radius: layout.radius() as f32,
                start_mask: layout.start_mask,
                fill_mask: layout.fill_mask,
                centered: layout.layout_position == 1,
                ground: &layout.tiles,
            };
            let origin = reservation::reserve_space(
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
                site: origin.map(|tile| LayoutSite {
                    tile,
                    position: layout
                        .center(tile)
                        .map(|v| crate::spatial::world_axis(v, map.side)),
                }),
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

//! Room population after ground layout placement and isolated tile cleanup.
use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use serde::Serialize;

use super::{
    ConnectedRegions, EncodedTopology, GroundEntity, RegionStory, RoomGraph, RoomNode,
    SurfaceRoads, SurfaceTerrain, TerrainStage, WorldRng,
    background::copied_node_order,
    ground,
    terrain::{self, Terrain},
};
use crate::vanilla::{
    PrefabSwaps, SurfaceRoadSetting,
    geometry::points::{invalid_tile, points_for_cached_site_into},
    ground_cleanup::clean_ground,
    population,
};

#[derive(Debug, Clone, Serialize)]
pub struct PopulatedRoom {
    pub room: String,
    pub points: usize,
    pub entities: Vec<GroundEntity>,
    /// The per-prefab values written to map.generated.densities for this room.
    /// A room that exhausts its points early never gets a density entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub densities: Option<BTreeMap<&'static str, f64>>,
}

/// First populated rooms of a stock small, roadless surface, in graph visitation order.
/// The world RNG continues through terrain, layouts, point shuffles and entity placement.
pub fn surface_population(seed: u32, limit: usize) -> Result<Vec<PopulatedRoom>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    with_population(seed, limit, false, |_, rooms, _, _| Ok(rooms))
}

pub(in crate::vanilla) fn with_population<R>(
    seed: u32,
    limit: usize,
    want_topology: bool,
    finish: impl FnOnce(SurfaceTerrain, Vec<PopulatedRoom>, &PrefabSwaps, &mut WorldRng) -> Result<R>,
) -> Result<R> {
    let mut rng = WorldRng::for_world(seed);
    let story = super::story_with_rng(seed, &mut rng)?;
    with_attempt_population(
        &story,
        &mut rng,
        limit,
        want_topology,
        SurfaceRoadSetting::Never,
        &|| Ok(()),
        |_, _, _, _, map, rooms, rng| finish(map, rooms, &story.prefab_swaps, rng),
    )
}

pub(super) fn with_attempt_population<R>(
    story: &super::SurfaceStory,
    rng: &mut WorldRng,
    limit: usize,
    want_topology: bool,
    roads: SurfaceRoadSetting,
    check: &impl Fn() -> Result<()>,
    finish: impl FnOnce(
        &ConnectedRegions<'_>,
        &EncodedTopology<'_>,
        &Terrain<'_>,
        Option<SurfaceRoads>,
        SurfaceTerrain,
        Vec<PopulatedRoom>,
        &mut WorldRng,
    ) -> Result<R>,
) -> Result<R> {
    terrain::with_story(story, rng, |connected, frame, terrain, rng| {
        check()?;
        let mut map = terrain.bake(story.seed, TerrainStage::Connected, rng);
        let roads = (roads == SurfaceRoadSetting::Default).then(|| terrain.roads(map.side));
        if let Some(roads) = &roads {
            roads.paint(&mut map);
        }
        let (placed, topology) = ground::place_measured(
            connected,
            frame,
            terrain,
            &mut map,
            rng,
            usize::MAX,
            want_topology,
        )?;
        map.ground = Some(placed);
        clean_ground(
            [map.side; 2],
            &mut map.tiles,
            &mut map.tiledata,
            &mut Vec::new(),
            None,
        )?;
        check()?;
        let rooms = populate(
            [&connected.story.mainland, &connected.story.lunar],
            connected.topology_graphs(),
            &connected.story.prefab_swaps,
            terrain,
            &mut map,
            rng,
            limit,
        )?;
        finish(connected, &topology, terrain, roads, map, rooms, rng)
    })
}

impl RegionStory {
    /// Object and layout tags are claimed during node construction, before the graph is visited.
    pub(super) fn rooms_in_tag_order(&self) -> Vec<&RoomNode> {
        let mut rooms = Vec::new();
        let mut graphs = HashMap::new();
        for graph in &self.graphs {
            graphs.insert(graph.task, graph);
            rooms.extend(
                graph
                    .nodes
                    .iter()
                    .filter(|room| room.id != "START" && room.name != "background"),
            );
        }
        for added in &self.decorations.rooms {
            rooms.push(&graphs[added.task].nodes[added.node]);
        }
        rooms
    }
}

pub(super) fn populate<'a>(
    regions: impl IntoIterator<Item = &'a RegionStory>,
    graphs: impl IntoIterator<Item = &'a RoomGraph>,
    swaps: &PrefabSwaps,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
    limit: usize,
) -> Result<Vec<PopulatedRoom>> {
    let mut extra_prefabs = HashMap::<&str, Vec<&'static str>>::new();
    let mut claimed = HashSet::new();
    for region in regions {
        for room in region.rooms_in_tag_order() {
            for &prefab in population::item_tags(room.template) {
                if claimed.insert(prefab) {
                    extra_prefabs.entry(&room.id).or_default().push(prefab);
                }
            }
        }
    }
    let site_tiles = terrain.site_tiles();
    let mut rooms = Vec::new();
    let mut scratch_tiles = Vec::new();
    let mut points = Vec::new();
    let mut pop_scratch = population::PopulateScratch::default();
    for graph in graphs {
        for i in copied_node_order(graph) {
            let room = &graph.nodes[i];
            let index = terrain.site_indices[room.id.as_str()];
            let site = &terrain.sites[index];
            if invalid_tile(site.tile)
                || super::cave_population::CustomTiles::for_room(room.template).is_some()
            {
                continue;
            }
            let Some(contents) = population::room(room.template)
                .with_context(|| format!("populate {} after {} rooms", room.id, rooms.len()))?
            else {
                continue;
            };
            points_for_cached_site_into(
                site_tiles.get(index),
                &map.tiles,
                &map.tiledata,
                || rng.next_word(),
                &mut scratch_tiles,
                &mut points,
            );
            if points.is_empty() {
                continue;
            }
            let (entities, densities) = population::populate_room(
                &contents,
                room.name == "background",
                swaps,
                extra_prefabs
                    .get(room.id.as_str())
                    .map_or(&[], Vec::as_slice),
                &points,
                map,
                &mut pop_scratch,
                || rng.unit(),
            );
            rooms.push(PopulatedRoom {
                room: room.id.clone(),
                points: points.len(),
                entities,
                densities,
            });
            if rooms.len() == limit {
                return Ok(rooms);
            }
        }
    }
    Ok(rooms)
}

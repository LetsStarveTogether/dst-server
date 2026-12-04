use anyhow::{Context, Result};
use serde::Serialize;

use super::{
    EncodedTopology, GroundEntity, GroundPlacement, PlacedLayout, PopulatedRoom, RegionStory,
    RoomNode, SurfaceTerrain, TerrainStage, TileFrame, WorldRng, add_loop_graph,
    attempts::AttemptRejected, background, cave_maze, cave_population, ground, links, partition,
    rooms, terrain::Terrain,
};
use crate::vanilla::{
    PrefabSwaps, StartingVariety, TaskSet,
    geometry::{self, SitePosition},
    ground_cleanup::clean_ground,
    layouts::select_layouts,
    options::SMALL_SIDE,
};

#[derive(Debug, Clone, Serialize)]
pub struct CaveStory {
    pub seed: u32,
    #[serde(skip)]
    minimum_side: u32,
    pub prefab_swaps: PrefabSwaps,
    pub region: RegionStory,
    /// Layout chosen by the first room that receives the BatBossCave_Spawner tag.
    pub bat_cave: PlacedLayout,
}

impl CaveStory {
    /// Center the site graph in the tile coordinates used by map generation.
    pub fn terrain_frame(&self) -> Result<TileFrame<'_>> {
        TileFrame::from_layout(self.sites(), self.minimum_side)
    }

    /// Positions before the cave is centered on its final tile grid.
    pub fn sites(&self) -> Vec<SitePosition<'_>> {
        geometry::layout_sites([self.minimum_side; 2], self.region.ordered_links(), 100)
    }
}

/// Generate the first attempt's room graphs for a small cave with the default DST_CAVE settings.
pub fn cave_story(seed: u32) -> Result<CaveStory> {
    let mut rng = WorldRng::for_world(seed);
    with_rng(seed, &mut rng)
}

pub(super) fn with_rng(seed: u32, rng: &mut WorldRng) -> Result<CaveStory> {
    let layouts = select_layouts(seed, TaskSet::Cave, StartingVariety::Default, rng)?;
    from_level(&layouts, SMALL_SIDE, 1, rng)
}

pub(in crate::vanilla) fn from_level(
    layouts: &crate::vanilla::LayoutSelection,
    minimum_side: u32,
    attempt: u8,
    rng: &mut WorldRng,
) -> Result<CaveStory> {
    let starts = [
        "RabbitArea",
        "RabbitTown",
        "RabbitSinkhole",
        "SpiderIncursion",
        "SinkholeForest",
        "SinkholeCopses",
        "SinkholeOasis",
        "GrasslandSinkhole",
        "GreenMushSinkhole",
        "GreenMushRabbits",
    ];
    let start_template = starts[rng.index(starts.len())?];
    let (order, _) = partition(layouts);
    let mut bat_cave = None;
    let mut graphs = order
        .entries()
        .map(|(task, ())| rooms::generate(task, rng, &mut bat_cave, attempt))
        .collect::<Result<Vec<_>>>()?;
    let links = links::link_region(&graphs, 1, rng)?;
    add_loop_graph(&mut graphs, &links, 1);
    let exit = format!("CaveExitTask{}", rng.index(starts.len())? + 1);
    let start = graphs
        .iter_mut()
        .find(|graph| graph.task == exit)
        .context("missing cave starting task")?;
    let neighbor = start.random_entrance(rng)?;
    start.edges.push([start.nodes.len(), neighbor]);
    start.nodes.push(RoomNode {
        id: "START".into(),
        name: "START",
        template: start_template,
        entrance: false,
        entrance_weight: 1,
        exit_weight: 1,
    });
    let decorations =
        background::decorate(&mut graphs, &links.edges, &layouts.tasks, rng, Some(1))?;
    Ok(CaveStory {
        seed: layouts.seed,
        minimum_side,
        prefab_swaps: layouts.prefab_swaps.clone(),
        region: RegionStory {
            graphs,
            links,
            decorations,
        },
        bat_cave: bat_cave.context("cave tasks have no bat boss spawner")?,
    })
}

/// Generate the first cave attempt through the requested stock stage.
/// Ground includes cell automata, mazes and authored layouts. Populated also cleans
/// disconnected terrain and places ordinary room entities.
pub fn cave_map(
    seed: u32,
    stage: TerrainStage,
    fields: &crate::MapFields,
) -> Result<crate::MapView> {
    anyhow::ensure!(
        stage != TerrainStage::Ocean,
        "caves have no ocean population stage"
    );
    with_terrain(seed, |story, frame, terrain, rng| {
        if matches!(stage, TerrainStage::Ground | TerrainStage::Populated) {
            let (mut map, initial, _) = place_ground(story, frame, terrain, rng, fields.topology)?;
            if stage == TerrainStage::Populated {
                map.populated_rooms = Some(populate(story, frame, terrain, &mut map, rng)?);
            }
            map.into_map_with_initial_entities(fields, initial)
        } else {
            terrain.bake(seed, stage, rng).into_map(fields)
        }
    })
}

pub(super) fn with_terrain<T>(
    seed: u32,
    apply: impl FnOnce(&CaveStory, &TileFrame<'_>, &Terrain<'_>, &mut WorldRng) -> Result<T>,
) -> Result<T> {
    let mut rng = WorldRng::for_world(seed);
    let story = with_rng(seed, &mut rng)?;
    with_story(&story, &mut rng, |frame, terrain, rng| {
        apply(&story, frame, terrain, rng)
    })
}

fn with_story<T>(
    story: &CaveStory,
    rng: &mut WorldRng,
    apply: impl FnOnce(&TileFrame<'_>, &Terrain<'_>, &mut WorldRng) -> Result<T>,
) -> Result<T> {
    let frame = story.terrain_frame()?;
    let terrain = Terrain::from_graphs(
        &story.region.graphs,
        story.region.ordered_links(),
        &frame,
        true,
    )?;
    apply(&frame, &terrain, rng)
}

fn place_ground<'a>(
    story: &'a CaveStory,
    frame: &TileFrame<'_>,
    terrain: &Terrain<'_>,
    rng: &mut WorldRng,
    want_topology: bool,
) -> Result<(SurfaceTerrain, Vec<GroundEntity>, EncodedTopology<'a>)> {
    let mut map = terrain.bake(story.seed, TerrainStage::Connected, rng);
    let mut entities = cave_population::set_tiles(story, terrain, &mut map, rng)?;
    let mut topology = story.topology_from_terrain(frame, terrain)?;
    topology.validate_areas()?;
    entities.extend(cave_maze::place(story, terrain, &mut map, rng)?);
    let layouts = ground::place_cave(story, &topology, terrain, &mut map, rng)?;
    let saved = want_topology
        .then(|| story.saved_topology(&topology))
        .transpose()?;
    let node_id_tiles = std::mem::take(&mut topology.node_id_tiles);
    map.ground = Some(GroundPlacement {
        node_names: topology.nodes.iter().map(|n| n.id.to_owned()).collect(),
        node_id_tiles,
        layouts,
        topology: saved,
        ocean_islands: Vec::new(),
    });
    map.stage = TerrainStage::Ground;
    Ok((map, entities, topology))
}

fn populate(
    story: &CaveStory,
    frame: &TileFrame<'_>,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
) -> Result<Vec<PopulatedRoom>> {
    let start = frame
        .sites
        .iter()
        .find(|s| s.id == "START")
        .context("missing cave start site")?;
    let cleanup = clean_ground(
        [frame.side; 2],
        &mut map.tiles,
        &mut map.tiledata,
        &mut Vec::new(),
        Some([start.x as f32 as u32, start.y as f32 as u32]),
    )?;
    if cleanup.retry {
        return Err(AttemptRejected(format!(
            "too many disconnected cave tiles: {}",
            cleanup.disconnected_replaced.unwrap_or_default()
        ))
        .into());
    }
    map.stage = TerrainStage::Populated;
    cave_population::populate(story, terrain, map, rng)
}

/// Populate the current attempt and preserve the insertion order of each prefab group.
pub(super) fn with_population<T>(
    story: &CaveStory,
    rng: &mut WorldRng,
    check: &impl Fn() -> Result<()>,
    finish: impl FnOnce(
        &EncodedTopology<'_>,
        &Terrain<'_>,
        SurfaceTerrain,
        Vec<PopulatedRoom>,
        Vec<GroundEntity>,
        &mut WorldRng,
    ) -> Result<T>,
) -> Result<T> {
    with_story(story, rng, |frame, terrain, rng| {
        check()?;
        let (mut map, mut entities, topology) = place_ground(story, frame, terrain, rng, false)?;
        for layout in &mut map.ground.as_mut().unwrap().layouts {
            entities.append(&mut layout.entities);
        }
        check()?;
        let rooms = populate(story, frame, terrain, &mut map, rng)?;
        finish(&topology, terrain, map, rooms, entities, rng)
    })
}

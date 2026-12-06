use anyhow::{Context, Result};
use serde::Serialize;

use super::{
    EncodedTopology, GroundEntity, LayoutMode, PlacedLayout, PopulatedRoom, RegionStory,
    SurfaceTerrain, TerrainStage, TileFrame, WorldRng, add_loop_graph, add_player_start,
    attempts::AttemptRejected, background, cave_maze, cave_population, ground, links, partition,
    rooms, terrain::Terrain,
};
use crate::vanilla::{
    CaveOptions, PrefabSwaps, TaskSet, geometry::SitePosition, ground_cleanup::clean_ground,
    layouts::select_layouts, options::DEFAULT_CAVE,
};

#[derive(Debug, Clone, Serialize)]
pub struct CaveStory {
    pub seed: u32,
    #[serde(skip)]
    minimum_side: u32,
    pub prefab_swaps: PrefabSwaps,
    pub region: RegionStory,
    /// Layout chosen by the first room that receives the BatBossCave_Spawner tag.
    pub bat_cave: Option<PlacedLayout>,
}

impl CaveStory {
    /// Center the site graph in the tile coordinates used by map generation.
    pub fn terrain_frame(&self) -> Result<TileFrame<'_>> {
        TileFrame::from_layout(self.sites(), self.minimum_side)
    }

    /// Positions before the cave is centered on its final tile grid.
    pub fn sites(&self) -> Vec<SitePosition<'_>> {
        self.region
            .layout_sites(self.minimum_side, &|| Ok(()))
            .expect("layout cannot be cancelled")
    }
}

/// Generate the first attempt's room graphs with the default DST_CAVE settings.
pub fn cave_story(seed: u32) -> Result<CaveStory> {
    with_rng(seed, &DEFAULT_CAVE, &mut WorldRng::for_world(seed))
}

pub(in crate::vanilla) fn with_rng(
    seed: u32,
    options: &CaveOptions,
    rng: &mut WorldRng,
) -> Result<CaveStory> {
    let layouts = select_layouts(seed, TaskSet::Cave, options.starting_variety, rng)?;
    from_level(&layouts, options.minimum_side, 1, rng)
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
    let links = links::link_region(&graphs, LayoutMode::RestrictNodesByKey, 1, rng)?;
    add_loop_graph(&mut graphs, &links, 1);
    let exit = rng.offset(starts.len());
    let task = if exit < starts.len() {
        format!("CaveExitTask{}", exit + 1)
    } else {
        links.starting_task.to_owned()
    };
    add_player_start(&mut graphs, &task, start_template, rng)?;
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
        bat_cave,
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
    cave_map_checked(seed, stage, fields, || Ok(()))
}

/// Project the first cave attempt, checking for cancellation during layout and between phases.
pub fn cave_map_checked(
    seed: u32,
    stage: TerrainStage,
    fields: &crate::MapFields,
    check: impl Fn() -> Result<()>,
) -> Result<crate::MapView> {
    anyhow::ensure!(
        stage != TerrainStage::Ocean,
        "caves have no ocean population stage"
    );
    with_terrain(seed, &DEFAULT_CAVE, &check, |story, frame, terrain, rng| {
        let (map, initial) = if matches!(stage, TerrainStage::Ground | TerrainStage::Populated) {
            let (mut map, initial, _) = place_ground(story, terrain, rng, fields.topology)?;
            if stage == TerrainStage::Populated {
                check()?;
                map.populated_rooms = Some(populate(story, frame, terrain, &mut map, rng)?);
            }
            (map, initial)
        } else {
            (terrain.bake_to(seed, stage, rng, Some(fields)), Vec::new())
        };
        check()?;
        map.into_map_with_initial_entities(fields, initial)
    })
}

pub(super) fn with_terrain<T>(
    seed: u32,
    options: &CaveOptions,
    check: &dyn Fn() -> Result<()>,
    apply: impl FnOnce(&CaveStory, &TileFrame<'_>, &Terrain<'_>, &mut WorldRng) -> Result<T>,
) -> Result<T> {
    check()?;
    let mut rng = WorldRng::for_world(seed);
    let story = with_rng(seed, options, &mut rng)?;
    with_story(&story, &mut rng, check, |frame, terrain, rng| {
        apply(&story, frame, terrain, rng)
    })
}

fn with_story<T>(
    story: &CaveStory,
    rng: &mut WorldRng,
    check: &dyn Fn() -> Result<()>,
    apply: impl FnOnce(&TileFrame<'_>, &Terrain<'_>, &mut WorldRng) -> Result<T>,
) -> Result<T> {
    let sites = story.region.layout_sites(story.minimum_side, check)?;
    let frame = TileFrame::from_layout(sites, story.minimum_side)?;
    let terrain = Terrain::for_cave(story, &frame)?;
    check()?;
    apply(&frame, &terrain, rng)
}

fn place_ground<'a>(
    story: &CaveStory,
    terrain: &Terrain<'a>,
    rng: &mut WorldRng,
    want_topology: bool,
) -> Result<(SurfaceTerrain, Vec<GroundEntity>, EncodedTopology<'a>)> {
    let mut map = terrain.bake(story.seed, rng);
    let mut entities = cave_population::set_tiles(terrain, &mut map, rng)?;
    let mut topology = terrain.topology();
    topology.validate_areas()?;
    entities.extend(cave_maze::place(story, terrain, &mut map, rng)?);
    let layouts = ground::place_cave(story, terrain, &mut map, rng)?;
    let saved = want_topology
        .then(|| terrain.saved_topology(&topology))
        .transpose()?;
    map.ground = Some(topology.take_ground(layouts, saved));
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
    super::populate::populate(
        [&story.region],
        &story.prefab_swaps,
        terrain,
        map,
        rng,
        usize::MAX,
    )
}

/// Populate the current attempt and preserve the insertion order of each prefab group.
pub(super) fn with_population<T>(
    story: &CaveStory,
    rng: &mut WorldRng,
    check: &dyn Fn() -> Result<()>,
    finish: impl FnOnce(
        &EncodedTopology<'_>,
        &Terrain<'_>,
        SurfaceTerrain,
        Vec<PopulatedRoom>,
        Vec<GroundEntity>,
        &mut WorldRng,
    ) -> Result<T>,
) -> Result<T> {
    with_story(story, rng, check, |frame, terrain, rng| {
        let (mut map, mut entities, topology) = place_ground(story, terrain, rng, false)?;
        for layout in &mut map.ground.as_mut().unwrap().layouts {
            entities.append(&mut layout.entities);
        }
        check()?;
        let rooms = populate(story, frame, terrain, &mut map, rng)?;
        finish(&topology, terrain, map, rooms, entities, rng)
    })
}

//! Room topology before the game's terrain and entity placement stages.

pub(in crate::vanilla) mod attempts;
pub use attempts::{GenerationCheckpoint, GenerationExhausted};
mod background;
mod background_rules;
pub(in crate::vanilla) mod cave;
mod cave_maze;
mod cave_population;
mod cave_rules;
pub use cave::{CaveStory, cave_map, cave_map_checked, cave_story};
mod ground;
mod links;
mod lock_rules;
mod placement;
mod populate;
pub mod regions;
mod roads;
pub use roads::{SurfaceRoads, surface_roads, surface_roads_checked};
mod room_rules;
mod rooms;
mod terrain;
#[cfg(test)]
mod tests;
mod topology;
mod topology_save;
mod world;

use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::HashMap;

pub use super::geometry::frame::TileFrame;
use super::geometry::{self, SitePosition};
use super::layouts::select_layouts;
use super::table::LuaTable;
use super::{
    LayoutSelection, PrefabSwaps, SurfaceOptions, SurfaceRoadSetting, TaskSet, WorldRng,
    options::DEFAULT_SURFACE,
};
pub use background::{AddedRoom, Decorations, PlacedLayout, RoomTemplate};
pub use ground::{GroundEntity, GroundLayout, GroundPlacement, LayoutSite, surface_ground_layouts};
use links::LayoutMode;
pub use links::RegionLinks;
pub use placement::{LayoutQuantity, LayoutRule};
pub(in crate::vanilla) use populate::with_population;
pub use populate::{PopulatedRoom, surface_population};
use regions::BucketOrder;
pub use rooms::{RoomGraph, RoomNode, TerrainFlags};
pub use terrain::{
    SurfaceTerrain, TerrainStage, surface_map, surface_map_checked, surface_terrain,
};
pub use topology::{EncodedTopology, TopologyNode};
pub use world::{
    VanillaWorld, cave_world, cave_world_checked, surface_world, surface_world_checked,
};

pub(in crate::vanilla) fn hundredths(value: f64) -> f64 {
    (value * 100.0).floor() / 100.0
}

#[derive(Debug, Clone, Serialize)]
pub struct SurfaceStory {
    pub seed: u32,
    #[serde(skip)]
    minimum_side: u32,
    #[serde(skip)]
    roads: SurfaceRoadSetting,
    /// Starting resource varieties used when expanding layout prefabs.
    pub prefab_swaps: PrefabSwaps,
    pub mainland: RegionStory,
    pub lunar: RegionStory,
    /// The site's geometric bucket tie order used to locate the two links to the island.
    pub bucket_order: BucketOrder,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegionStory {
    /// Task graphs in creation order. Each edge uses local indices into its graph's nodes.
    pub graphs: Vec<RoomGraph>,
    pub links: RegionLinks,
    pub decorations: Decorations,
}

/// Mainland sites after the first 100 layout passes and the two bridges to the lunar island.
#[derive(Debug, Clone, Serialize)]
pub struct ConnectedRegions<'a> {
    #[serde(skip)]
    story: &'a SurfaceStory,
    pub mainland_sites: Vec<SitePosition<'a>>,
    pub bridges: [regions::RegionBridge; 2],
}

impl ConnectedRegions<'_> {
    /// Center the complete surface and project its positions into the game's tile coordinates.
    pub fn terrain_frame(&self) -> Result<TileFrame<'_>> {
        TileFrame::from_layout(self.surface_sites(), self.story.minimum_side)
    }

    /// All task graphs, including the two bridges that attach the lunar island.
    pub fn graphs(&self) -> impl Iterator<Item = &RoomGraph> {
        self.story
            .mainland
            .graphs
            .iter()
            .chain(&self.story.lunar.graphs)
            .chain(self.bridges.iter().map(|bridge| &bridge.graph))
    }

    /// Add the lunar region and both bridges, then run the extra 50 spring layout passes.
    pub fn surface_sites(&self) -> Vec<SitePosition<'_>> {
        self.surface_sites_checked(&|| Ok(()))
            .expect("layout cannot be cancelled")
    }

    /// Check for cancellation during the final spring layout.
    pub fn surface_sites_checked(
        &self,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Vec<SitePosition<'_>>> {
        geometry::extend_sites(
            [self.story.minimum_side; 2],
            self.ordered_links(),
            &self.mainland_sites,
            50,
            check,
        )
    }

    fn ordered_links(&self) -> Vec<[&str; 2]> {
        let mut links = self.story.mainland.ordered_links();
        links.extend(self.story.lunar.ordered_links());
        for bridge in &self.bridges {
            let graph = &bridge.graph;
            for &[a, b] in &graph.edges {
                links.push([graph.nodes[a].id.as_str(), graph.nodes[b].id.as_str()]);
            }
            links.extend(
                bridge
                    .external_edges
                    .iter()
                    .map(|[a, b]| [a.as_str(), b.as_str()]),
            );
        }
        links
    }
}

impl SurfaceStory {
    /// Initial site positions, before the first spring layout and Voronoi pass.
    pub fn initial_sites(&self) -> Vec<SitePosition<'_>> {
        geometry::initial_sites([self.minimum_side; 2], self.mainland.ordered_links())
    }

    /// Compute the site positions needed to attach both ends of the lunar region.
    pub fn connect_regions(&self) -> Result<ConnectedRegions<'_>> {
        self.connect_regions_checked(&|| Ok(()))
    }

    /// Check for cancellation during the mainland spring layout.
    pub fn connect_regions_checked(
        &self,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ConnectedRegions<'_>> {
        let mainland_sites = self.mainland.layout_sites(self.minimum_side, check)?;
        let positions: HashMap<_, _> = mainland_sites
            .iter()
            .map(|site| {
                (
                    site.id,
                    [f64::from(site.x as f32), f64::from(site.y as f32)],
                )
            })
            .collect();
        let ends = regions::mainland_endpoints(&self.mainland.graphs, self.bucket_order, |id| {
            positions.get(id).copied()
        })?;
        let bridges = regions::lunar_bridges(ends, &self.lunar.links);
        Ok(ConnectedRegions {
            story: self,
            mainland_sites,
            bridges,
        })
    }
}

impl RegionStory {
    fn layout_sites(
        &self,
        minimum_side: u32,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Vec<SitePosition<'_>>> {
        geometry::extend_sites([minimum_side; 2], self.ordered_links(), &[], 100, check)
    }

    fn ordered_links(&self) -> Vec<[&str; 2]> {
        let mut tasks: HashMap<_, _> = self
            .graphs
            .iter()
            .map(|graph| (graph.task, (graph, graph.edges.len())))
            .collect();
        for added in &self.decorations.rooms {
            tasks.get_mut(added.task).unwrap().1 -= 1;
        }
        let mut edges = Vec::new();
        let mut player_start = None;
        for graph in &self.graphs {
            let (_, base_edges) = tasks[graph.task];
            for &[a, b] in &graph.edges[..base_edges] {
                let link = [graph.nodes[a].id.as_str(), graph.nodes[b].id.as_str()];
                if link[0] == "START" {
                    player_start = Some(link);
                } else {
                    edges.push(link);
                }
            }
        }
        // The server links the tasks, attaches START, then creates background and cove rooms.
        edges.extend(
            self.links
                .edges
                .iter()
                .map(|[a, b]| [a.as_str(), b.as_str()]),
        );
        edges.extend(player_start);
        for added in &self.decorations.rooms {
            let (graph, _) = tasks[added.task];
            let [a, b] = graph.edges[added.edge];
            edges.push([graph.nodes[a].id.as_str(), graph.nodes[b].id.as_str()]);
        }
        edges
    }
}

/// Generate the first attempt's room graphs and layout assignments for a default forest.
/// Call [`SurfaceStory::connect_regions`] for its two lunar bridges.
pub fn surface_story(seed: u32) -> Result<SurfaceStory> {
    story_with_rng(seed, &DEFAULT_SURFACE, &mut WorldRng::for_world(seed))
}

fn story_with_rng(seed: u32, options: &SurfaceOptions, rng: &mut WorldRng) -> Result<SurfaceStory> {
    let layouts = select_layouts(seed, TaskSet::Forest, options.starting_variety, rng)?;
    story_from_level(&layouts, options, rng)
}

fn story_from_level(
    layouts: &LayoutSelection,
    options: &SurfaceOptions,
    rng: &mut WorldRng,
) -> Result<SurfaceStory> {
    let (mainland_order, island_order) = partition(layouts);
    let mainland = make_mainland(layouts, mainland_order, rng)?;
    // InitializeNodePoints uses a separate stream. The first Voronoi pass and site reads
    // do not advance this RNG; FindMainlandNodesForNewRegion then shuffles nine buckets.
    let bucket_order = BucketOrder::shuffle(rng)?;
    let lunar = make_lunar(layouts, island_order, has_loop(&mainland.links), rng)?;
    Ok(SurfaceStory {
        seed: layouts.seed,
        minimum_side: options.minimum_side,
        roads: options.roads,
        prefab_swaps: layouts.prefab_swaps.clone(),
        mainland,
        lunar,
        bucket_order,
    })
}

fn make_lunar(
    layouts: &LayoutSelection,
    order: TaskOrder,
    mainland_looped: bool,
    rng: &mut WorldRng,
) -> Result<RegionStory> {
    let next_blank = 1 + usize::from(mainland_looped);
    let mut graphs = room_graphs(order, rng)?;
    let links = links::link_region(&graphs, LayoutMode::RestrictNodesByKey, next_blank, rng)?;
    let decorations =
        background::decorate_lunar_region(&mut graphs, &links.edges, &layouts.tasks, rng)?;
    add_loop_graph(&mut graphs, &links, next_blank);
    Ok(RegionStory {
        graphs,
        links,
        decorations,
    })
}

type TaskOrder = LuaTable<&'static str, ()>;

fn partition(layouts: &LayoutSelection) -> (TaskOrder, TaskOrder) {
    // Story indexes all tasks by id, then indexes each region in that dictionary's slot order.
    let mut all = TaskOrder::new();
    for task in &layouts.tasks {
        all.insert_new(task.id, ());
    }
    let mut mainland = TaskOrder::new();
    let mut lunar = TaskOrder::new();
    for (task, ()) in all.entries() {
        if task.starts_with("MoonIsland_") {
            lunar.insert_new(task, ());
        } else {
            mainland.insert_new(task, ());
        }
    }
    (mainland, lunar)
}

fn room_graphs(order: TaskOrder, rng: &mut WorldRng) -> Result<Vec<RoomGraph>> {
    order
        .entries()
        .map(|(task, ())| rooms::generate(task, rng, &mut None, 1))
        .collect()
}

fn has_loop(links: &RegionLinks) -> bool {
    links
        .edges
        .last()
        .is_some_and(|edge| edge[1].starts_with("LOOP_BLANK_SUB "))
}

fn add_loop_graph(graphs: &mut Vec<RoomGraph>, links: &RegionLinks, index: usize) {
    if has_loop(links) {
        graphs.push(RoomGraph {
            task: if index == 1 {
                "LOOP_BLANK1"
            } else {
                "LOOP_BLANK2"
            },
            nodes: vec![RoomNode {
                id: format!("LOOP_BLANK_SUB {index}"),
                name: "LOOP_BLANK_SUB",
                template: "LOOP_BLANK_SUB",
                entrance: false,
                entrance_weight: 1,
                exit_weight: 1,
            }],
            edges: Vec::new(),
        });
    }
}

fn make_mainland(
    layouts: &LayoutSelection,
    order: TaskOrder,
    rng: &mut WorldRng,
) -> Result<RegionStory> {
    let mut graphs = room_graphs(order, rng)?;
    let links = links::link_region(&graphs, LayoutMode::LinkNodesByKeys, 1, rng)?;
    add_loop_graph(&mut graphs, &links, 1);
    // _AddPlayerStartNode draws from valid_start_tasks even though the default has one entry.
    let task = rng.pick(&["Make a pick"]).unwrap_or(links.starting_task);
    add_player_start(&mut graphs, task, "Clearing", rng)?;
    let decorations =
        background::decorate_mainland(&mut graphs, &links.edges, &layouts.tasks, rng)?;
    Ok(RegionStory {
        graphs,
        links,
        decorations,
    })
}

fn add_player_start(
    graphs: &mut [RoomGraph],
    task: &str,
    template: &'static str,
    rng: &mut WorldRng,
) -> Result<()> {
    let start = graphs
        .iter_mut()
        .find(|graph| graph.task == task)
        .with_context(|| format!("missing starting task {task}"))?;
    let neighbor = start.random_entrance(rng)?;
    start.edges.push([start.nodes.len(), neighbor]);
    start.nodes.push(RoomNode {
        id: "START".into(),
        name: "START",
        template,
        entrance: false,
        entrance_weight: 1,
        exit_weight: 1,
    });
    Ok(())
}

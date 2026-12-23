use std::{cell::OnceCell, collections::HashMap};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{
    CaveStory, ConnectedRegions, DEFAULT_SURFACE, GroundPlacement, PopulatedRoom, RoomGraph,
    SurfaceOptions, TileFrame, WorldRng, ground, story_with_rng, with_population,
};
use crate::vanilla::geometry::{self, SiteCell, frame::TerrainSite};

/// Terrain checkpoints shared by forest and cave generation.
/// Ground includes authored layouts. Populated follows terrain cleanup and ordinary room placement.
/// Ocean is only available on the forest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TerrainStage {
    Converted,
    Separated,
    #[default]
    Connected,
    Ground,
    Populated,
    Ocean,
}

#[derive(Debug, Clone, Serialize)]
pub struct SurfaceTerrain {
    pub seed: u32,
    pub stage: TerrainStage,
    pub side: u32,
    /// Native tile ids, indexed by `y * side + x`.
    pub tiles: Vec<u16>,
    /// Packed visual variations and flags in the same tile order.
    pub tiledata: Vec<u16>,
    /// Ordered layout attempts, populated when the game's ConvertGround phase completes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ground: Option<GroundPlacement>,
    /// Room populations in graph traversal order, after cleanup and before ocean placement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub populated_rooms: Option<Vec<PopulatedRoom>>,
    /// Prefill layouts, five water populations and monkey docks, in native insertion order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocean_entities: Option<Vec<super::GroundEntity>>,
}

impl SurfaceTerrain {
    /// Reserve a land tile and return the entity position before optional random offsets.
    pub(in crate::vanilla) fn reserve_entity(&mut self, position: [f64; 2]) -> Option<[f64; 2]> {
        let side = f64::from(self.side);
        if position.iter().any(|&v| !(0.0..side).contains(&v)) {
            return None;
        }
        let index = position[1] as usize * self.side as usize + position[0] as usize;
        if !crate::vanilla::map::land(self.tiles[index]) {
            return None;
        }
        self.tiledata[index] |= 0x4000;
        Some(position.map(|v| crate::spatial::world_axis(v, self.side)))
    }
}

/// Generate the requested stage of the first default survival forest attempt.
pub fn surface_terrain(seed: u32, stage: TerrainStage) -> Result<SurfaceTerrain> {
    generate(seed, stage, None, &|| Ok(()))
}

/// Generate and project the requested layers in the same surface attempt.
pub fn surface_map(
    seed: u32,
    stage: TerrainStage,
    fields: &crate::MapFields,
) -> Result<crate::MapView> {
    surface_map_checked(seed, stage, fields, || Ok(()))
}

/// Project the first surface attempt, checking for cancellation during layout and between phases.
pub fn surface_map_checked(
    seed: u32,
    stage: TerrainStage,
    fields: &crate::MapFields,
    check: impl Fn() -> Result<()>,
) -> Result<crate::MapView> {
    let map = generate(seed, stage, Some(fields), &check)?;
    check()?;
    map.into_map(fields)
}

fn generate(
    seed: u32,
    stage: TerrainStage,
    fields: Option<&crate::MapFields>,
    check: &dyn Fn() -> Result<()>,
) -> Result<SurfaceTerrain> {
    let want_topology = fields.is_some_and(|fields| fields.topology);
    if matches!(stage, TerrainStage::Populated | TerrainStage::Ocean) {
        return with_population(
            seed,
            &DEFAULT_SURFACE,
            usize::MAX,
            want_topology,
            check,
            |mut map, rooms, swaps, rng| {
                if stage == TerrainStage::Ocean {
                    check()?;
                    return Ok(
                        crate::vanilla::ocean::from_rooms(map, rooms, swaps, rng)?.into_terrain()
                    );
                }
                map.populated_rooms = Some(rooms);
                map.stage = stage;
                Ok(map)
            },
        );
    }
    with_terrain(
        seed,
        &DEFAULT_SURFACE,
        check,
        |connected, _, terrain, rng| {
            let mut map = terrain.bake_to(seed, stage, rng, fields);
            if stage == TerrainStage::Ground {
                check()?;
                let (ground, ..) =
                    ground::place(connected, terrain, &mut map, rng, usize::MAX, want_topology)?;
                map.ground = Some(ground);
                map.stage = stage;
            }
            Ok(map)
        },
    )
}

pub(super) fn with_terrain<R>(
    seed: u32,
    options: &SurfaceOptions,
    check: &dyn Fn() -> Result<()>,
    run: impl FnOnce(&ConnectedRegions<'_>, &TileFrame<'_>, &Terrain<'_>, &mut WorldRng) -> Result<R>,
) -> Result<R> {
    check()?;
    let mut rng = WorldRng::for_world(seed);
    let story = story_with_rng(seed, options, &mut rng)?;
    with_story(&story, &mut rng, check, run)
}

pub(super) fn with_story<R>(
    story: &super::SurfaceStory,
    rng: &mut WorldRng,
    check: &dyn Fn() -> Result<()>,
    run: impl FnOnce(&ConnectedRegions<'_>, &TileFrame<'_>, &Terrain<'_>, &mut WorldRng) -> Result<R>,
) -> Result<R> {
    let connected = story.connect_regions_checked(check)?;
    let frame =
        TileFrame::from_layout(connected.surface_sites_checked(check)?, story.minimum_side)?;
    let terrain = Terrain::new(&connected, &frame)?;
    check()?;
    run(&connected, &frame, &terrain, rng)
}

pub(super) enum Story<'a> {
    Forest(&'a ConnectedRegions<'a>),
    Cave(&'a CaveStory),
}

pub(super) struct Terrain<'a> {
    pub(super) side: u32,
    pub(super) sites: Vec<TerrainSite<'a>>,
    pub(super) cells: Vec<SiteCell<'a>>,
    pub(super) links: Vec<[usize; 2]>,
    pub(super) site_indices: HashMap<&'a str, usize>,
    pub(super) story: Story<'a>,
    topology_graphs: OnceCell<Vec<&'a RoomGraph>>,
    landmasses: OnceCell<geometry::landmasses::Landmasses>,
    site_tiles: OnceCell<geometry::raster::SiteTiles>,
}

impl<'a> Terrain<'a> {
    pub(super) fn topology_graphs(&self) -> &[&'a RoomGraph] {
        self.topology_graphs.get_or_init(|| match self.story {
            Story::Forest(connected) => connected.topology_graphs(),
            Story::Cave(story) => story.topology_graphs(),
        })
    }

    pub(super) fn site_tiles(&self) -> &geometry::raster::SiteTiles {
        self.site_tiles.get_or_init(|| {
            let positions = self.sites.iter().map(|site| site.position);
            geometry::raster::SiteTiles::new(self.side, positions, &self.cells)
        })
    }

    pub(super) fn landmasses(&self) -> &geometry::landmasses::Landmasses {
        self.landmasses.get_or_init(|| {
            geometry::landmasses::Landmasses::new(
                &self.sites,
                &self.cells,
                &self.links,
                matches!(self.story, Story::Cave(_)),
            )
        })
    }

    /// GetEncodedMap repairs isolated tiles and exports room adjacency.
    /// The navigation grid is derived directly from `tiles` only when needed.
    pub(super) fn finish_map(&self, map: &mut SurfaceTerrain) -> Result<Vec<Vec<u16>>> {
        let side = self.side as usize;
        crate::vanilla::ground_cleanup::replace_singles(side, side, &mut map.tiles);
        self.landmasses().adjacency()
    }

    pub(super) fn bake(&self, seed: u32, rng: &mut WorldRng) -> SurfaceTerrain {
        self.bake_to(seed, TerrainStage::Connected, rng, None)
    }

    pub(super) fn bake_to(
        &self,
        seed: u32,
        stage: TerrainStage,
        rng: &mut WorldRng,
        fields: Option<&crate::MapFields>,
    ) -> SurfaceTerrain {
        // Edge painters need the full buffer. Later layouts also need the RNG advanced.
        let early_stage = matches!(
            stage,
            TerrainStage::Converted | TerrainStage::Separated | TerrainStage::Connected
        );
        let tiledata = if early_stage
            && fields.is_some_and(|fields| !fields.grids.contains(&crate::GridLayer::TileData))
        {
            vec![0; (self.side as usize).pow(2)]
        } else {
            geometry::raster::variations(self.side, rng)
        };
        let mut map = SurfaceTerrain {
            seed,
            stage: TerrainStage::Converted,
            side: self.side,
            tiles: geometry::raster::rasterize(self.side, &self.sites, self.site_tiles()),
            tiledata,
            ground: None,
            populated_rooms: None,
            ocean_entities: None,
        };
        if stage != TerrainStage::Converted {
            self.separate(&mut map);
        }
        if matches!(stage, TerrainStage::Connected | TerrainStage::Ground) {
            self.connect(&mut map);
        }
        map
    }

    pub(super) fn new(connected: &'a ConnectedRegions<'_>, frame: &TileFrame<'a>) -> Result<Self> {
        Self::from_graphs(
            connected.graphs(),
            connected.ordered_links(),
            frame,
            Story::Forest(connected),
        )
    }

    pub(super) fn for_cave(story: &'a CaveStory, frame: &TileFrame<'a>) -> Result<Self> {
        Self::from_graphs(
            &story.region.graphs,
            story.region.ordered_links(),
            frame,
            Story::Cave(story),
        )
    }

    fn from_graphs(
        graphs: impl IntoIterator<Item = &'a RoomGraph>,
        edges: Vec<[&'a str; 2]>,
        frame: &TileFrame<'a>,
        story: Story<'a>,
    ) -> Result<Self> {
        let mut rooms = HashMap::with_capacity(frame.sites.len());
        for graph in graphs {
            for room in &graph.nodes {
                rooms.insert(room.id.as_str(), (graph.task, room));
            }
        }
        let mut sites = Vec::with_capacity(frame.sites.len());
        let mut indices = HashMap::with_capacity(frame.sites.len());
        for (index, site) in frame.sites.iter().enumerate() {
            let (task, room) = rooms
                .get(site.id)
                .with_context(|| format!("missing room for site {}", site.id))?;
            let data = room.site_data()?;
            sites.push(TerrainSite {
                position: [site.x as f32, site.y as f32],
                // LinkRegions registers a new parent with the same name before each bridge room.
                parent: if room.template == "REGION_LINK_SUB" {
                    site.id
                } else {
                    task
                },
                kind: data.kind,
                connection: data.connection,
                tile: data.tile,
                flags: room.terrain_flags(),
            });
            indices.insert(site.id, index);
        }
        // Blank rooms only face the later area check, after terrain consumes RNG.
        for &i in &frame.overlaps {
            if sites[i].kind != 1 {
                return Err(super::attempts::AttemptRejected(format!(
                    "WorldGen_Commit: empty cell for {}",
                    frame.sites[i].id
                ))
                .into());
            }
        }
        let links = edges
            .into_iter()
            .map(|[a, b]| [indices[a], indices[b]])
            .collect();
        let cells = geometry::site_cells(frame.side, &frame.sites)?;
        Ok(Self {
            side: frame.side,
            sites,
            cells,
            links,
            site_indices: indices,
            story,
            topology_graphs: OnceCell::new(),
            landmasses: OnceCell::new(),
            site_tiles: OnceCell::new(),
        })
    }

    pub(super) fn separate(&self, map: &mut SurfaceTerrain) {
        geometry::islands::separate_islands(
            [self.side; 2],
            &mut map.tiles,
            &mut map.tiledata,
            &self.cells,
            &self.sites,
            &self.links,
        );
        map.stage = TerrainStage::Separated;
    }

    pub(super) fn connect(&self, map: &mut SurfaceTerrain) {
        geometry::connectivity::force_connectivity(
            [self.side; 2],
            &mut map.tiles,
            &mut map.tiledata,
            &self.sites,
            &self.cells,
            &self.links,
        );
        map.stage = TerrainStage::Connected;
    }
}

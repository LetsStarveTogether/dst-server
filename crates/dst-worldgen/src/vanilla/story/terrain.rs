use std::{cell::OnceCell, collections::HashMap};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{
    ConnectedRegions, GroundPlacement, PopulatedRoom, TileFrame, WorldRng, ground, story_with_rng,
    with_population,
};
use crate::vanilla::geometry::{self, SiteCell, frame::TerrainSite};

/// Terrain checkpoints shared by forest and cave generation.
/// Ground includes authored layouts. Populated follows terrain cleanup and ordinary room placement.
/// Ocean is only available on the forest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TerrainStage {
    Converted,
    Separated,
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
        Some(position.map(|v| (v - side / 2.0) * 4.0))
    }
}

/// Generate the requested land tiles from a seed for the first attempt of a
/// standard, small, roadless survival surface on build 763928.
pub fn surface_terrain(seed: u32, stage: TerrainStage) -> Result<SurfaceTerrain> {
    generate(seed, stage, false)
}

/// Generate and project the requested layers in the same surface attempt.
pub fn surface_map(
    seed: u32,
    stage: TerrainStage,
    fields: &crate::MapFields,
) -> Result<crate::MapView> {
    generate(seed, stage, fields.topology)?.into_map(fields)
}

fn generate(seed: u32, stage: TerrainStage, want_topology: bool) -> Result<SurfaceTerrain> {
    if stage == TerrainStage::Ocean {
        return crate::vanilla::ocean::with_ocean(seed, want_topology, |ocean, _| {
            Ok(ocean.into_terrain())
        });
    }
    if stage == TerrainStage::Populated {
        return with_population(seed, usize::MAX, want_topology, |mut map, rooms, _, _| {
            map.populated_rooms = Some(rooms);
            map.stage = stage;
            Ok(map)
        });
    }
    with_terrain(seed, |connected, frame, terrain, rng| {
        let mut map = terrain.bake(seed, stage, rng);
        if stage == TerrainStage::Ground {
            map.ground = Some(ground::place(
                connected,
                frame,
                terrain,
                &mut map,
                rng,
                usize::MAX,
                want_topology,
            )?);
            map.stage = stage;
        }
        Ok(map)
    })
}

pub(super) fn with_terrain<R>(
    seed: u32,
    run: impl FnOnce(&ConnectedRegions<'_>, &TileFrame<'_>, &Terrain<'_>, &mut WorldRng) -> Result<R>,
) -> Result<R> {
    let mut rng = WorldRng::for_world(seed);
    let story = story_with_rng(seed, &mut rng)?;
    with_story(&story, &mut rng, run)
}

pub(super) fn with_story<R>(
    story: &super::SurfaceStory,
    rng: &mut WorldRng,
    run: impl FnOnce(&ConnectedRegions<'_>, &TileFrame<'_>, &Terrain<'_>, &mut WorldRng) -> Result<R>,
) -> Result<R> {
    let connected = story.connect_regions()?;
    let frame = connected.terrain_frame()?;
    let terrain = Terrain::new(&connected, &frame)?;
    run(&connected, &frame, &terrain, rng)
}

pub(super) struct Terrain<'a> {
    side: u32,
    pub(super) sites: Vec<TerrainSite<'a>>,
    pub(super) cells: Vec<SiteCell<'a>>,
    pub(super) links: Vec<[usize; 2]>,
    pub(super) site_indices: HashMap<&'a str, usize>,
    join_islands: bool,
    landmasses: OnceCell<geometry::landmasses::Landmasses>,
    site_tiles: OnceCell<geometry::raster::SiteTiles>,
}

impl<'a> Terrain<'a> {
    pub(super) fn site_tiles(&self) -> &geometry::raster::SiteTiles {
        self.site_tiles
            .get_or_init(|| geometry::raster::SiteTiles::new(self.side, &self.sites, &self.cells))
    }

    pub(super) fn landmasses(&self) -> &geometry::landmasses::Landmasses {
        self.landmasses.get_or_init(|| {
            geometry::landmasses::Landmasses::new(
                &self.sites,
                &self.cells,
                &self.links,
                self.join_islands,
            )
        })
    }

    /// GetEncodedMap repairs isolated tiles before exporting navigation and room adjacency.
    pub(super) fn encode_map(&self, map: &mut SurfaceTerrain) -> Result<(Vec<u16>, Vec<Vec<u16>>)> {
        let side = self.side as usize;
        crate::vanilla::ground_cleanup::replace_singles(side, side, &mut map.tiles);
        Ok((
            geometry::encoding::navigation(&map.tiles),
            self.landmasses().adjacency()?,
        ))
    }

    pub(super) fn bake(
        &self,
        seed: u32,
        stage: TerrainStage,
        rng: &mut WorldRng,
    ) -> SurfaceTerrain {
        let mut map = self.convert(seed, rng);
        if stage != TerrainStage::Converted {
            self.separate(&mut map);
        }
        if matches!(stage, TerrainStage::Connected | TerrainStage::Ground) {
            self.connect(&mut map);
        }
        map
    }

    pub(super) fn new(connected: &'a ConnectedRegions<'_>, frame: &TileFrame<'a>) -> Result<Self> {
        Self::from_graphs(connected.graphs(), connected.ordered_links(), frame, false)
    }

    pub(super) fn from_graphs(
        graphs: impl IntoIterator<Item = &'a super::RoomGraph>,
        edges: Vec<[&'a str; 2]>,
        frame: &TileFrame<'a>,
        join_islands: bool,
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
            join_islands,
            landmasses: OnceCell::new(),
            site_tiles: OnceCell::new(),
        })
    }

    pub(super) fn convert(&self, seed: u32, rng: &mut WorldRng) -> SurfaceTerrain {
        SurfaceTerrain {
            seed,
            stage: TerrainStage::Converted,
            side: self.side,
            tiles: geometry::raster::rasterize_cached(self.side, &self.sites, self.site_tiles()),
            tiledata: geometry::raster::variations(self.side, rng),
            ground: None,
            populated_rooms: None,
            ocean_entities: None,
        }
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

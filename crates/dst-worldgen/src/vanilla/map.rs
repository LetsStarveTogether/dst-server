use std::collections::BTreeMap;

use anyhow::{Context, Result};

use super::{GAME_BUILD, GroundEntity, SurfaceTerrain, TerrainStage};
use crate::decode::world::json_u64;
use crate::{GridLayer, Layer, MapEntity, MapFields, MapOrigin, MapStage, MapView};

/// TileGroupManager:IsLandTile on build 763928 includes both allocated ID ranges.
pub(super) fn land(tile: u16) -> bool {
    matches!(tile, 2..=127 | 256..=10_497)
}

pub(super) fn impassable(tile: u16) -> bool {
    matches!(tile, 1 | 128..=200 | 14_595..=18_691)
}

impl GroundEntity {
    pub(super) fn ids(&self) -> Result<(Option<u64>, Option<u64>)> {
        let id = self
            .properties
            .get("id")
            .map(json_u64)
            .transpose()
            .context("invalid entity ID")?;
        let target = self
            .properties
            .get("data")
            .and_then(|d| d.get("teleporter"))
            .and_then(|t| t.get("target"))
            .map(json_u64)
            .transpose()
            .context("invalid teleporter target")?;
        Ok((id, target))
    }
}

impl SurfaceTerrain {
    /// Project the current terrain into a view while retaining its actual generation stage.
    pub fn into_map(self, fields: &MapFields) -> Result<MapView> {
        self.into_map_with_initial_entities(fields, Vec::new())
    }

    pub(super) fn into_map_with_initial_entities(
        self,
        requested: &MapFields,
        initial: Vec<GroundEntity>,
    ) -> Result<MapView> {
        let fields = requested.for_view();
        let tiledata = if fields.grids.contains(&GridLayer::TileData) {
            Layer::Present(self.tiledata)
        } else {
            Layer::NotRequested
        };
        let want_node_ids = fields.grids.contains(&GridLayer::NodeIdTileMap);
        let mut topology = unavailable(fields.topology);
        let mut node_grid = unavailable(want_node_ids);
        let mut grid_node_ids = None;
        let mut island = None;
        let layouts = if let Some(ground) = self.ground {
            if fields.want_hermit_island() {
                island = ground.hermit_island;
            }
            if fields.topology {
                topology = Layer::Present(
                    ground
                        .topology
                        .context("request topology when generating the map with surface_map")?,
                );
            }
            if want_node_ids {
                node_grid = Layer::Present(ground.node_id_tiles);
                if !fields.topology {
                    grid_node_ids = Some(ground.node_names.into());
                }
            }
            Some(ground.layouts)
        } else {
            None
        };
        let mut entities: BTreeMap<_, _> = fields
            .prefabs
            .iter()
            .map(|name| {
                let layer = if layouts.is_some() {
                    Layer::Present(Vec::new())
                } else {
                    Layer::Missing
                };
                (name.clone(), layer)
            })
            .collect();
        if !entities.is_empty()
            && let Some(layouts) = layouts
        {
            let placed = layouts.into_iter().flat_map(|layout| layout.entities);
            let populated = self
                .populated_rooms
                .into_iter()
                .flatten()
                .flat_map(|room| room.entities);
            let ocean = self.ocean_entities.into_iter().flatten();
            for entity in initial
                .into_iter()
                .chain(placed)
                .chain(populated)
                .chain(ocean)
            {
                if let Some(Layer::Present(group)) = entities.get_mut(entity.prefab) {
                    let (id, target) = entity.ids()?;
                    group.push(MapEntity {
                        x: entity.x,
                        z: entity.z,
                        id,
                        target,
                    });
                }
            }
        }
        Ok(MapView {
            width: self.side,
            height: self.side,
            tiles: self.tiles,
            tile_names: TILE_NAMES
                .iter()
                .map(|&(id, name)| (id, name.to_owned()))
                .collect(),
            origin: MapOrigin {
                build: Some(GAME_BUILD.to_string()),
                seed: Some(self.seed.into()),
                stage: match self.stage {
                    TerrainStage::Converted => MapStage::AfterTileConversion,
                    TerrainStage::Separated => MapStage::AfterIslandSeparation,
                    TerrainStage::Connected => MapStage::AfterConnectivity,
                    TerrainStage::Ground => MapStage::AfterGroundLayouts,
                    TerrainStage::Populated => MapStage::AfterRoomPopulation,
                    TerrainStage::Ocean => MapStage::AfterOceanPopulation,
                },
                ..Default::default()
            },
            grids: [
                (GridLayer::TileData, tiledata),
                (
                    GridLayer::Nav,
                    unavailable(fields.grids.contains(&GridLayer::Nav)),
                ),
                (GridLayer::NodeIdTileMap, node_grid),
            ]
            .into(),
            roads: unavailable(fields.roads),
            topology,
            adjacency: unavailable(fields.adjacency),
            grid_node_ids,
            hermit_island: island,
            entities,
        })
    }
}

// Auxiliary layers enter the native save at different stages.
fn unavailable<T>(requested: bool) -> Layer<T> {
    if requested {
        Layer::Missing
    } else {
        Layer::NotRequested
    }
}

// world_tile_map from an unmodded 763928 world. Saved and modded maps supply their own dictionary.
pub(in crate::vanilla) const TILE_NAMES: &[(u16, &str)] = &[
    (1, "IMPASSABLE"),
    (2, "ROAD"),
    (3, "ROCKY"),
    (4, "DIRT"),
    (5, "SAVANNA"),
    (6, "GRASS"),
    (7, "FOREST"),
    (8, "MARSH"),
    (9, "WEB"),
    (10, "WOODFLOOR"),
    (11, "CARPET"),
    (12, "CHECKER"),
    (13, "CAVE"),
    (14, "FUNGUS"),
    (15, "SINKHOLE"),
    (16, "UNDERROCK"),
    (17, "MUD"),
    (18, "BRICK"),
    (19, "BRICK_GLOW"),
    (20, "TILES"),
    (21, "TILES_GLOW"),
    (22, "TRIM"),
    (23, "TRIM_GLOW"),
    (24, "FUNGUSRED"),
    (25, "FUNGUSGREEN"),
    (30, "DECIDUOUS"),
    (31, "DESERT_DIRT"),
    (32, "SCALE"),
    (33, "LAVAARENA_FLOOR"),
    (34, "LAVAARENA_TRIM"),
    (35, "QUAGMIRE_PEATFOREST"),
    (36, "QUAGMIRE_PARKFIELD"),
    (37, "QUAGMIRE_PARKSTONE"),
    (38, "QUAGMIRE_GATEWAY"),
    (39, "QUAGMIRE_SOIL"),
    (41, "QUAGMIRE_CITYSTONE"),
    (42, "PEBBLEBEACH"),
    (43, "METEOR"),
    (44, "SHELLBEACH"),
    (45, "ARCHIVE"),
    (46, "FUNGUSMOON"),
    (47, "FARMING_SOIL"),
    (120, "FUNGUSMOON_NOISE"),
    (121, "METEORMINE_NOISE"),
    (122, "METEORCOAST_NOISE"),
    (123, "DIRT_NOISE"),
    (124, "ABYSS_NOISE"),
    (125, "GROUND_NOISE"),
    (126, "CAVE_NOISE"),
    (127, "FUNGUS_NOISE"),
    (128, "UNDERGROUND"),
    (151, "WALL_ROCKY"),
    (152, "WALL_DIRT"),
    (153, "WALL_MARSH"),
    (154, "WALL_CAVE"),
    (155, "WALL_FUNGUS"),
    (156, "WALL_SINKHOLE"),
    (157, "WALL_MUD"),
    (158, "WALL_TOP"),
    (159, "WALL_WOOD"),
    (160, "WALL_HUNESTONE"),
    (161, "WALL_HUNESTONE_GLOW"),
    (162, "WALL_STONEEYE"),
    (163, "WALL_STONEEYE_GLOW"),
    (200, "FAKE_GROUND"),
    (201, "OCEAN_COASTAL"),
    (202, "OCEAN_COASTAL_SHORE"),
    (203, "OCEAN_SWELL"),
    (204, "OCEAN_ROUGH"),
    (205, "OCEAN_BRINEPOOL"),
    (206, "OCEAN_BRINEPOOL_SHORE"),
    (207, "OCEAN_HAZARDOUS"),
    (208, "OCEAN_WATERLOG"),
    (247, "OCEAN_END"),
    (256, "COTL_BRICK"),
    (257, "MONKEY_GROUND"),
    (258, "LUNAR_MARSH"),
    (259, "SHADOW_MARSH"),
    (260, "VENT"),
    (261, "VAULT"),
    (262, "VAULT_CLEAN"),
    (263, "MONKEY_DOCK"),
    (264, "OCEAN_ICE"),
    (265, "CHARLIE_VINE"),
    (266, "ROPE_BRIDGE"),
    (267, "WAGSTAFF_FLOOR"),
    (268, "COTL_GOLD"),
    (269, "MOSAIC_GREY"),
    (270, "MOSAIC_RED"),
    (271, "MOSAIC_BLUE"),
    (272, "CARPET2"),
    (273, "BEARD_RUG"),
    (274, "RIFT_MOON"),
    (8449, "VENT_NOISE"),
    (65535, "INVALID"),
];

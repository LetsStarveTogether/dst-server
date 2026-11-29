//! Cave rooms with a custom tile generator in build 763928 (map/room_functions.lua).

use anyhow::Result;

use super::{GroundEntity, SurfaceTerrain, WorldRng, placement::flattened_rooms, terrain::Terrain};
use crate::vanilla::{
    geometry::{
        automaton::run_ca,
        points::{SitePoint, points_for_site_into},
    },
    population::scattered_position,
};

#[derive(Clone, Copy)]
pub(super) enum CustomTiles {
    RabbitSinkhole,
    SpiderIncursion,
    GreenMushNoise,
}

impl CustomTiles {
    pub(super) fn for_room(template: &str) -> Option<Self> {
        Some(match template {
            "RabbitSinkhole" => Self::RabbitSinkhole,
            "SpiderIncursion" => Self::SpiderIncursion,
            "GreenMushNoise" => Self::GreenMushNoise,
            _ => return None,
        })
    }

    fn settings(self) -> (u8, Option<usize>) {
        match self {
            Self::RabbitSinkhole => (8, None),
            Self::SpiderIncursion => (3, None),
            Self::GreenMushNoise => (8, Some(2)),
        }
    }

    /// Translate the single native GetPointsForSite result taken after RunCA.
    /// The fifth authored layer is never selected: Lua tests type - 1 < #translate.
    pub(super) fn translate(
        self,
        points: &[SitePoint],
        centroid: [f32; 2],
        map: &mut SurfaceTerrain,
        rng: &mut WorldRng,
    ) -> Vec<GroundEntity> {
        let mut entities = Vec::new();
        if points.is_empty() {
            return entities;
        }
        let mut layers = match self {
            Self::RabbitSinkhole => [
                (6, "sapling", 5),
                (6, "grass", 10),
                (6, "grass", 12),
                (6, "evergreen", 10),
            ],
            Self::SpiderIncursion => [
                (15, "grass", 3),
                (15, "sapling", 5),
                (6, "grass", 10),
                (6, "grass", 12),
            ],
            Self::GreenMushNoise => [
                (25, "mushtree_small", 20),
                (25, "mushtree_small", 20),
                (25, "mushtree_small", 20),
                (15, "evergreen", 20),
            ],
        };
        for point in points {
            if let 2..=5 = point.tile {
                let (tile, prefab, left) = &mut layers[usize::from(point.tile - 2)];
                let position = [f64::from(point.x), f64::from(point.y)];
                translate_tile(map, position, *tile);
                if *left > 0 {
                    *left -= 1;
                    emit(map, position, prefab, rng, &mut entities);
                }
            }
        }
        if !matches!(self, Self::GreenMushNoise) {
            let position = centroid.map(f64::from);
            translate_tile(map, position, 7);
            emit(map, position, "cavelight", rng, &mut entities);
        }
        entities
    }
}

/// Called immediately after ForceConnectivity, before the cave encodes its topology.
pub(super) fn set_tiles(
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
) -> Result<Vec<GroundEntity>> {
    let site_tiles = terrain.site_tiles();
    let mut scratch_tiles = Vec::new();
    let mut points = Vec::new();
    let mut entities = Vec::new();
    for room in flattened_rooms(terrain.topology_graphs()) {
        let Some(custom) = CustomTiles::for_room(room.template) else {
            continue;
        };
        let index = terrain.site_indices[room.id.as_str()];
        let cell = &terrain.cells[index];
        let cached = site_tiles.get(index);
        let (iterations, random_points) = custom.settings();
        run_ca(
            map,
            cell.centroid,
            &cell.polygon,
            cached,
            iterations,
            random_points,
            rng,
        )?;
        points_for_site_into(
            cached,
            &map.tiles,
            &map.tiledata,
            || rng.next_word(),
            &mut scratch_tiles,
            &mut points,
        );
        entities.extend(custom.translate(&points, cell.centroid, map, rng));
    }
    Ok(entities)
}

fn translate_tile(map: &mut SurfaceTerrain, [x, y]: [f64; 2], tile: u16) {
    let index = y as usize * map.side as usize + x as usize;
    map.tiles[index] = tile;
    map.tiledata[index] &= !0x4000;
}

fn emit(
    map: &mut SurfaceTerrain,
    position: [f64; 2],
    prefab: &'static str,
    rng: &mut WorldRng,
    entities: &mut Vec<GroundEntity>,
) {
    if let Some(position) = map.reserve_entity(position) {
        let [x, z] = scattered_position(position, || rng.unit());
        entities.push(GroundEntity {
            prefab,
            x,
            z,
            properties: Default::default(),
        });
    }
}

#[cfg(test)]
mod tests;

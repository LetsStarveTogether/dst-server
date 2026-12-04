//! The standard small, roadless surface through the end of monkey island dock generation.

#[cfg(test)]
mod tests;

use anyhow::Result;
use serde::Serialize;

use super::{
    IMPASSABLE, OceanLayout, OceanLayouts, OceanPopulation, convert_impassable_to_water,
    generate_monkey_docks, ocean, place_water_layouts, populate,
};
use crate::vanilla::{
    GroundEntity, PrefabSwaps, SurfaceTerrain, TerrainStage, WorldRng,
    story::{PopulatedRoom, with_population},
};

#[derive(Debug, Clone, Serialize)]
pub struct OceanSurface {
    /// Terrain and topology at dock completion. `into_terrain` collects every group for projection.
    pub map: SurfaceTerrain,
    pub rooms: Vec<PopulatedRoom>,
    pub prefill: Vec<OceanLayout>,
    pub water: OceanPopulation,
    pub docks: Vec<GroundEntity>,
}

impl OceanSurface {
    /// Entities in the order the game appended them to each prefab's save group.
    pub fn entities(&self) -> impl Iterator<Item = &GroundEntity> {
        self.map
            .ground
            .iter()
            .flat_map(|g| &g.layouts)
            .flat_map(|l| &l.entities)
            .chain(self.rooms.iter().flat_map(|r| &r.entities))
            .chain(self.prefill.iter().flat_map(|l| &l.entities))
            .chain(self.water.entities())
            .chain(&self.docks)
    }

    /// Move the entities into the map projection after all ocean stages have completed.
    pub fn into_terrain(mut self) -> SurfaceTerrain {
        self.map.populated_rooms = Some(self.rooms);
        self.map.ocean_entities = Some(
            self.prefill
                .into_iter()
                .flat_map(|layout| layout.entities)
                .chain(self.water.rooms.into_iter().flat_map(|room| {
                    room.layouts
                        .into_iter()
                        .flat_map(|layout| layout.entities)
                        .chain(room.entities)
                }))
                .chain(self.docks)
                .collect(),
        );
        self.map
    }
}

pub fn surface_ocean(seed: u32, want_topology: bool) -> Result<OceanSurface> {
    with_ocean(seed, want_topology, |surface, _| Ok(surface))
}

pub(in crate::vanilla) fn with_ocean<R>(
    seed: u32,
    want_topology: bool,
    finish: impl FnOnce(OceanSurface, &mut WorldRng) -> Result<R>,
) -> Result<R> {
    with_population(seed, usize::MAX, want_topology, |map, rooms, swaps, rng| {
        let surface = from_rooms(map, rooms, swaps, rng)?;
        finish(surface, rng)
    })
}

pub(in crate::vanilla) fn from_rooms(
    mut map: SurfaceTerrain,
    rooms: Vec<PopulatedRoom>,
    swaps: &PrefabSwaps,
    rng: &mut WorldRng,
) -> Result<OceanSurface> {
    let (prefill, water) = populate_water(&mut map, swaps, rng)?;
    finish_docks(map, rooms, prefill, water, rng)
}

fn populate_water(
    map: &mut SurfaceTerrain,
    swaps: &PrefabSwaps,
    rng: &mut WorldRng,
) -> Result<(Vec<OceanLayout>, OceanPopulation)> {
    let prefill = place_water_layouts(OceanLayouts::Prefill, map, swaps, rng)?;
    convert_impassable_to_water([map.side; 2], &mut map.tiles, || rng.unit())?;
    // The blend writes every ocean or impassable tile, even when its value stays equal.
    // Each SetTile without a fourth argument clears that tile's reservation.
    for (&tile, flags) in map.tiles.iter().zip(&mut map.tiledata) {
        if ocean(tile) || tile == IMPASSABLE {
            *flags &= !0x4000;
        }
    }
    let water = populate(map, swaps, rng)?;
    Ok((prefill, water))
}

fn finish_docks(
    mut map: SurfaceTerrain,
    rooms: Vec<PopulatedRoom>,
    prefill: Vec<OceanLayout>,
    water: OceanPopulation,
    rng: &mut WorldRng,
) -> Result<OceanSurface> {
    // Three marker prefabs occur together in the positioned monkey island layout.
    let markers = water
        .entities()
        .filter(|e| {
            matches!(
                e.prefab,
                "monkeyisland_center"
                    | "monkeyisland_direction"
                    | "monkeyisland_dockgen_safeareacenter"
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    let docks = generate_monkey_docks(&mut map, &markers, rng)?;
    map.stage = TerrainStage::Ocean;
    Ok(OceanSurface {
        map,
        rooms,
        prefill,
        water,
        docks,
    })
}

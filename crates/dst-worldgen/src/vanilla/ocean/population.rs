//! Stock PopulateWaterType visits five water types, interleaving layouts and scattered entities.
use anyhow::Result;
use serde::Serialize;

use super::{
    COASTAL, HAZARDOUS, OceanLayout, OceanLayouts, ROUGH, SHORE, SWELL, place_water_layouts,
};
use crate::vanilla::{
    GroundEntity, PrefabSwaps, SurfaceTerrain, WorldRng,
    population::{Choices, scattered_position},
};

#[derive(Debug, Clone, Serialize)]
pub struct OceanPopulation {
    pub rooms: Vec<WaterPopulation>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaterPopulation {
    pub tile: u16,
    pub layouts: Vec<OceanLayout>,
    pub entities: Vec<GroundEntity>,
}

impl OceanPopulation {
    /// Entities in the order the game appends them, including each water type's layouts.
    pub fn entities(&self) -> impl Iterator<Item = &GroundEntity> {
        self.rooms.iter().flat_map(|room| {
            room.layouts
                .iter()
                .flat_map(|layout| &layout.entities)
                .chain(&room.entities)
        })
    }
}

struct WaterType {
    tile: u16,
    layouts: Option<OceanLayouts>,
    chance: f64,
    weights: &'static [(&'static str, f64)],
}

// Literal fields from map/rooms/forest/terrain_ocean.lua. Story:GetRoom copies each table once.
const TYPES: &[WaterType] = &[
    WaterType {
        tile: SHORE,
        layouts: None,
        chance: 0.005,
        weights: &[("wobster_den_spawner_shore", 1.0)],
    },
    WaterType {
        tile: COASTAL,
        layouts: Some(OceanLayouts::Coastal),
        chance: 0.01,
        weights: &[
            ("driftwood_log", 3.0),
            ("bullkelp_plant", 6.0),
            ("messagebottle", 0.24),
            ("boat_otterden", 1.0),
        ],
    },
    WaterType {
        tile: SWELL,
        layouts: Some(OceanLayouts::Swell),
        chance: 0.004,
        weights: &[
            ("seastack", 1.0),
            ("seastack_spawner_swell", 0.10),
            ("oceanfish_shoalspawner", 0.08),
        ],
    },
    WaterType {
        tile: ROUGH,
        layouts: Some(OceanLayouts::Rough),
        chance: 0.01,
        weights: &[
            ("seastack", 1.0),
            ("seastack_spawner_rough", 0.09),
            ("waterplant_spawner_rough", 0.04),
        ],
    },
    WaterType {
        tile: HAZARDOUS,
        layouts: None,
        chance: 0.15,
        weights: &[
            ("boatfragment03", 1.0),
            ("boatfragment04", 1.0),
            ("boatfragment05", 1.0),
            ("seastack", 1.0),
        ],
    },
];

pub(in crate::vanilla) fn populate(
    map: &mut SurfaceTerrain,
    swaps: &PrefabSwaps,
    rng: &mut WorldRng,
) -> Result<OceanPopulation> {
    let mut rooms = Vec::with_capacity(TYPES.len());
    for water in TYPES {
        let layouts = match water.layouts {
            Some(kind) => place_water_layouts(kind, map, swaps, rng)?,
            None => Vec::new(),
        };
        rooms.push(WaterPopulation {
            tile: water.tile,
            layouts,
            entities: scatter(water, map, rng)?,
        });
    }
    Ok(OceanPopulation { rooms })
}

const EDGE: usize = 4;

fn scatter(
    water: &WaterType,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
) -> Result<Vec<GroundEntity>> {
    if water.tile == HAZARDOUS {
        sample_count_positions(map, rng)?;
    }
    let choices = Choices::from_room(water.weights, water.tile);
    let side = map.side as usize;
    let half_side = f64::from(map.side) / 2.0;
    let mut entities = Vec::new();
    for y in EDGE..side - EDGE {
        for x in EDGE..side - EDGE {
            let i = y * side + x;
            // Distribution checks only the tile type; a layout may have reserved the tile.
            if map.tiles[i] == water.tile
                && rng.unit() < water.chance
                && let Some(prefab) = choices.pick(&mut || rng.unit())
            {
                map.tiledata[i] |= 0x4000;
                let base = [x, y].map(|v| (v as f64 - half_side) * 4.0);
                let [x, z] = scattered_position(base, || rng.unit());
                entities.push(GroundEntity {
                    prefab,
                    x,
                    z,
                    properties: Default::default(),
                });
            }
        }
    }
    Ok(entities)
}

// Hazardous has an empty countprefabs table. GetRandomWaterPoints still selects and shuffles
// up to 10 free cells before distribution. Only the number found can affect later draws.
fn sample_count_positions(map: &SurfaceTerrain, rng: &mut WorldRng) -> Result<()> {
    let side = map.side as usize;
    let span = side - 2 * EDGE;
    let mut count = 0;
    for step in [263, 137, 67, 31, 17, 9, 5, 3, 1] {
        let start_x = rng.index(span + 1)?;
        let start_y = rng.index(span + 1)?;
        'scan: for j in (0..span).step_by(step) {
            let y = (start_y + j) % span + EDGE;
            for i in (0..span).step_by(step) {
                let x = (start_x + i) % span + EDGE;
                let index = y * side + x;
                if map.tiles[index] == HAZARDOUS && map.tiledata[index] & 0x4000 == 0 {
                    count += 1;
                    if count == 10 {
                        break 'scan;
                    }
                }
            }
        }
        if count == 10 {
            break;
        }
    }
    for remaining in (2..=count).rev() {
        rng.index(remaining)?;
    }
    Ok(())
}

#[cfg(test)]
pub(in crate::vanilla) fn assert_native_ordinary(
    seed: u32,
    ocean: &OceanPopulation,
    rng: &WorldRng,
) {
    use crate::vanilla::tests::hex;
    use serde::Deserialize;
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeMap, fmt::Write};

    #[derive(Deserialize)]
    struct Fixture {
        ocean_population: BTreeMap<u32, Sample>,
    }
    #[derive(Deserialize)]
    struct Sample {
        entities_per_room: Vec<usize>,
        sha256: String,
        next_word: u32,
    }

    let samples: Fixture =
        serde_json::from_str(include_str!("../../../tests/fixtures/native-763928.json")).unwrap();
    let Some(reference) = samples.ocean_population.get(&seed) else {
        return;
    };
    let mut rows = String::new();
    let mut counts = Vec::new();
    for room in &ocean.rooms {
        writeln!(rows, "ROOM\t{}", room.tile).unwrap();
        counts.push(room.entities.len());
        for entity in &room.entities {
            writeln!(
                rows,
                "ENTITY\t{}\t{:.2}\t{:.2}",
                entity.prefab, entity.x, entity.z
            )
            .unwrap();
        }
    }
    assert_eq!(counts, reference.entities_per_room, "ocean seed {seed}");
    assert_eq!(
        hex(&Sha256::digest(rows)),
        reference.sha256,
        "ocean entities for {seed}"
    );
    assert_eq!(
        rng.clone().next_word(),
        reference.next_word,
        "ocean next draw for {seed}"
    );
}

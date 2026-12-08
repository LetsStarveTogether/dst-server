//! Stock PopulateWaterType visits five water types, interleaving layouts and scattered entities.
use anyhow::{Result, ensure};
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
    let mut matched = Vec::with_capacity(side);
    for y in EDGE..side - EDGE {
        let row_start = y * side;
        find_matching_tiles(
            &map.tiles[row_start + EDGE..row_start + side - EDGE],
            water.tile,
            &mut matched,
        );
        for &offset in &matched {
            let x = EDGE + offset;
            let i = row_start + x;
            // Distribution checks only the tile type; a layout may have reserved the tile.
            if rng.unit() < water.chance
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

fn find_matching_tiles(row: &[u16], target: u16, out: &mut Vec<usize>) {
    out.clear();
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available on this host.
        unsafe { find_matching_tiles_avx2(row, target, out) };
        return;
    }
    for (x, &tile) in row.iter().enumerate() {
        if tile == target {
            out.push(x);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn find_matching_tiles_avx2(row: &[u16], target: u16, out: &mut Vec<usize>) {
    use std::arch::x86_64::*;

    let needle = _mm256_set1_epi16(target as i16);
    let len = row.len();
    let ptr = row.as_ptr();
    let mut x = 0;
    while x + 16 <= len {
        // SAFETY: `x + 16 <= len`, so reading 16 u16 values (32 bytes) is in-bounds.
        let chunk = unsafe { _mm256_loadu_si256(ptr.add(x) as *const __m256i) };
        let eq = _mm256_cmpeq_epi16(chunk, needle);
        let mask = _mm256_movemask_epi8(eq) as u32;
        if mask != 0 {
            // Each matching u16 sets two adjacent byte bits; mask to the even bits and scan in order.
            let mut m = mask & 0x5555_5555;
            while m != 0 {
                let k = (m.trailing_zeros() >> 1) as usize;
                out.push(x + k);
                m &= m - 1;
            }
        }
        x += 16;
    }
    while x < len {
        if row[x] == target {
            out.push(x);
        }
        x += 1;
    }
}

// Hazardous has an empty countprefabs table. GetRandomWaterPoints still selects and shuffles
// up to 10 free cells before distribution. Only the number found can affect later draws.
fn sample_count_positions(map: &SurfaceTerrain, rng: &mut WorldRng) -> Result<()> {
    let side = map.side as usize;
    let span = side - 2 * EDGE;
    let mut count = 0;
    for step in [263, 137, 67, 31, 17, 9, 5, 3, 1] {
        let start_x = rng.offset(span + 1);
        let start_y = rng.offset(span + 1);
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
    // With an odd number of points, Lua 5.1's #points includes the slot beyond a trailing hole.
    let visible = rng.shuffle(&mut [(); 10][..count]).len();
    ensure!(
        visible == count || count.is_multiple_of(2),
        "missing shuffled water point"
    );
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

    let samples: Fixture = crate::vanilla::tests::native_fixture();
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

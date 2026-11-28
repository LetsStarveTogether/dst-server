use super::{convert_impassable_to_water, generate_monkey_docks};
use crate::vanilla::{GroundEntity, SurfaceTerrain, TerrainStage};
use crate::vanilla::{rng::WorldRng, tests::tile_digest};
use image::ImageFormat;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[test]
fn compares_every_ocean_tile_and_the_last_rng_draw_with_build_763928() {
    // tests/worldgen/ocean_probe.py samples the native entry, exit and existing RNG calls.
    // Each 16-bit PNG contains the original GetTile(x,y) IDs before ocean generation.
    // The offsets count draws since math.randomseed(seed), including the discarded first word.
    // 947801 is the first attempt. That world retries later in required entity placement.
    let cases = [
        (
            81731,
            include_bytes!("../../../tests/fixtures/ocean/81731.png").as_slice(),
            213265,
            "9f51d2a26bbc90edfc10136b8deae50be62c5464f06bf4d8a0ef90f5fb2492c1",
            2533696112,
        ),
        (
            947801,
            include_bytes!("../../../tests/fixtures/ocean/947801.png").as_slice(),
            225462,
            "bd2fc6d089ccd63ccf352056b05c0e47070061823c393bdb0cc28fd4cc30284e",
            2082523605,
        ),
    ];
    for (seed, before, offset, expected, final_draw) in cases {
        let image = image::load_from_memory_with_format(before, ImageFormat::Png)
            .unwrap()
            .into_luma16();
        let size = [image.width(), image.height()];
        let mut tiles = image.into_raw();
        let mut rng = WorldRng::seeded(seed);
        for _ in 0..offset {
            rng.unit();
        }
        let mut calls = 0;
        let mut last = 0.;
        convert_impassable_to_water(size, &mut tiles, || {
            calls += 1;
            last = rng.unit();
            last
        })
        .unwrap();
        assert_eq!(tile_digest(&tiles), expected, "seed {seed}");
        assert_eq!(calls, 10 + 2 * (size[0] + size[1]));
        assert_eq!(
            (last * f64::from(u32::MAX)).round() as u32,
            final_draw,
            "seed {seed}"
        );
    }
}

#[test]
fn a_painted_unknown_tile_can_start_the_next_coastal_square() {
    let mut tiles = [0; 12];
    let mut expected = [super::COASTAL; 12];
    tiles[0] = super::IMPASSABLE;
    for x in [4, 7] {
        tiles[x] = 2;
        expected[x] = 2;
    }
    super::Grid {
        width: 12,
        height: 1,
        tiles: &mut tiles,
    }
    .square_fill();
    assert_eq!(tiles, expected);
}

#[test]
fn ocean_noise_preserves_shores_and_other_impassable_ids() {
    use super::{Grid, HAZARDOUS, IMPASSABLE, ROUGH, SWELL};

    let row = [0, 2, 128, 201, 202, 204, 205, 207, 208, 14_595, u16::MAX];
    let mut tiles = [row; 7];
    let mut expected = tiles;
    // Full scalar octave sums for these points exercise both fallbacks and skipped rows.
    for (x, y, tile) in [
        (6, 0, HAZARDOUS),
        (8, 0, SWELL),
        (5, 2, ROUGH),
        (9, 4, SWELL),
        (4, 6, ROUGH),
        (10, 6, HAZARDOUS),
    ] {
        tiles[y][x] = IMPASSABLE;
        expected[y][x] = tile;
    }
    let mut draws = [0.0, 1.0, 0.25, 0.75, 1.0, 0.0].into_iter();
    Grid {
        width: row.len() as i64,
        height: tiles.len() as i64,
        tiles: tiles.as_flattened_mut(),
    }
    .noise(&mut || draws.next().unwrap());
    assert_eq!(tiles, expected);
    assert_eq!(draws.next(), None);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn simd_ocean_noise_matches_portable_bit_for_bit() {
    let image = image::load_from_memory_with_format(
        include_bytes!("../../../tests/fixtures/ocean/81731.png"),
        ImageFormat::Png,
    )
    .unwrap()
    .into_luma16();
    let (width, height) = (image.width() as usize, image.height() as usize);
    let mut base_tiles = image.into_raw();
    {
        let mut grid = super::Grid {
            width: width as i64,
            height: height as i64,
            tiles: &mut base_tiles,
        };
        grid.square_fill();
        grid.ground_fill();
    }

    let mut rng = WorldRng::seeded(81731);
    for _ in 0..213265 {
        rng.unit();
    }
    let mut offset = |extent: i64| ((2 * extent + 1) as f64 * rng.unit()).floor() - extent as f64;
    let mut pair = || [offset(width as i64), offset(height as i64)];
    let water = pair();
    let _ = pair();
    let grave = pair();
    let water_x = super::axis_octaves::<6>(width as i64, water[0], 3.0);
    let water_y = super::axis_octaves::<6>(height as i64, water[1], 3.0);
    let grave_x = super::axis_octaves::<4>(width as i64, grave[0], 18.0);
    let grave_y = super::axis_octaves::<4>(height as i64, grave[1], 18.0);
    let axes = super::NoiseAxes {
        water_oct: std::array::from_fn(|oct| super::OctaveRowAxis::from_octaves(&water_x, oct)),
        grave_oct: std::array::from_fn(|oct| super::OctaveRowAxis::from_octaves(&grave_x, oct)),
        water_x,
        water_y,
        grave_x,
        grave_y,
    };

    let mut port = base_tiles.clone();
    super::noise_impl(&mut port, width, &axes);

    if std::arch::is_x86_feature_detected!("avx2") {
        let mut avx2 = base_tiles.clone();
        unsafe { super::noise_avx2(&mut avx2, width, &axes) };
        assert_eq!(port, avx2);
    }
    if std::arch::is_x86_feature_detected!("avx512f") {
        let mut avx512 = base_tiles.clone();
        unsafe { super::noise_avx512(&mut avx512, width, &axes) };
        assert_eq!(port, avx512);
    }
}

#[derive(Deserialize)]
struct DockCase {
    seed: u32,
    side: u32,
    offset: usize,
    next: u32,
    markers: BTreeMap<String, Vec<Map<String, Value>>>,
    tiles: Vec<(usize, u16)>,
    tiles_sha: String,
    #[serde(default)]
    flags: Vec<(usize, u16)>,
    flags_sha: Option<String>,
    entities: usize,
    entities_sha: String,
}

#[test]
fn monkey_island_docks_match_native_terrain_and_ordered_prefabs() {
    for sample in [
        include_str!("../../../tests/fixtures/ocean/docks-12346.json"),
        include_str!("../../../tests/fixtures/ocean/docks-81731.json"),
    ] {
        let case: DockCase = serde_json::from_str(sample).unwrap();
        let mut rng = WorldRng::seeded(case.seed);
        for _ in 0..case.offset {
            rng.next_word();
        }
        // Unobserved cells are invalid. The generated docks must fit the original sparse reads.
        let len = case.side as usize * case.side as usize;
        let mut terrain = SurfaceTerrain {
            seed: case.seed,
            stage: TerrainStage::Populated,
            side: case.side,
            tiles: vec![u16::MAX; len],
            tiledata: vec![u16::MAX; len],
            ground: None,
            populated_rooms: None,
            ocean_entities: None,
        };
        for (i, tile) in case.tiles {
            terrain.tiles[i] = tile;
        }
        for (i, word) in case.flags {
            terrain.tiledata[i] = word;
        }
        let mut markers = Vec::new();
        for prefab in [
            "monkeyisland_center",
            "monkeyisland_direction",
            "monkeyisland_dockgen_safeareacenter",
        ] {
            for mut properties in case.markers[prefab].clone() {
                let x = properties.remove("x").unwrap().as_f64().unwrap();
                let z = properties.remove("z").unwrap().as_f64().unwrap();
                markers.push(GroundEntity {
                    prefab,
                    x,
                    z,
                    properties,
                });
            }
        }
        let entities = generate_monkey_docks(&mut terrain, &markers, &mut rng).unwrap();
        if let Some(expected) = case.flags_sha {
            assert_eq!(
                tile_digest(&terrain.tiledata),
                expected,
                "tiledata {}",
                case.seed
            );
        }
        let entity_count = entities.len();
        let mut hash = Sha256::new();
        for entity in entities {
            hash.update(entity.prefab.as_bytes());
            hash.update([0]);
            hash.update(entity.x.to_le_bytes());
            hash.update(entity.z.to_le_bytes());
            hash.update(serde_json::to_vec(&entity.properties).unwrap());
            hash.update(b"\n");
        }
        assert_eq!(
            (
                rng.next_word(),
                tile_digest(&terrain.tiles),
                entity_count,
                crate::vanilla::tests::hex(&hash.finalize())
            ),
            (case.next, case.tiles_sha, case.entities, case.entities_sha),
            "seed {}",
            case.seed
        );
    }
}

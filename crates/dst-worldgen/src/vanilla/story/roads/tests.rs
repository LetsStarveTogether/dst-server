use super::*;
use crate::vanilla::tests::{SMALL_SURFACE, hex, tile_digest};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[test]
fn rejects_the_native_five_attempts_without_a_complete_forest() -> Result<()> {
    use crate::vanilla::{
        GenerationExhausted, SurfaceOptions, small_surface_overrides, surface_world,
    };

    let mut level = small_surface_overrides();
    level["roads"] = "default".into();
    let options = SurfaceOptions::from_overrides(&level)?;
    let result = surface_world(4_319_701, "0000000000000000", &options);
    let error = result
        .err()
        .expect("the dedicated server exhausted all attempts");
    let exhausted = error.downcast_ref::<GenerationExhausted>().unwrap();
    assert_eq!((exhausted.seed, exhausted.attempts), (4_319_701, 5));
    assert_eq!(
        error.to_string(),
        "world generation rejected all five attempts for seed 4319701"
    );
    assert!(
        error
            .root_cause()
            .to_string()
            .contains("missing required prefab [charlie_stage_post]")
    );
    Ok(())
}

#[derive(Deserialize)]
struct Observation {
    side: u32,
    roads: usize,
    points: usize,
    sha256: String,
    minimum: Option<usize>,
}

#[derive(Deserialize)]
struct Case {
    seed: u32,
    raw: Observation,
    saved: Option<Observation>,
    raster: Option<Raster>,
}

#[derive(Deserialize)]
struct Raster {
    before_tiles_sha256: String,
    after_tiles_sha256: String,
    before_tiledata_sha256: String,
    after_tiledata_sha256: String,
    road_mask_sha256: String,
}

impl Raster {
    fn check(&self, map: &mut SurfaceTerrain, roads: &SurfaceRoads) {
        assert_eq!(tile_digest(&map.tiles), self.before_tiles_sha256);
        assert_eq!(tile_digest(&map.tiledata), self.before_tiledata_sha256);
        roads.paint(map);
        assert_eq!(tile_digest(&map.tiles), self.after_tiles_sha256);
        assert_eq!(tile_digest(&map.tiledata), self.after_tiledata_sha256);
        let mask: Vec<u8> = map
            .tiledata
            .iter()
            .map(|&flags| u8::from(flags & 0x2000 != 0))
            .collect();
        assert_eq!(hex(&Sha256::digest(mask)), self.road_mask_sha256);
    }
}

#[test]
fn matches_native_roads_and_the_sparse_saved_world_table() {
    let cases: Vec<Case> = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/surface-roads-763928.json"
    ))
    .unwrap();
    for case in cases {
        let roads = with_terrain(
            case.seed,
            &SMALL_SURFACE,
            &|| Ok(()),
            |_, frame, terrain, rng| {
                let roads = terrain.roads(frame.side);
                if let Some(sample) = case.raster {
                    let mut map = terrain.bake(case.seed, rng);
                    sample.check(&mut map, &roads);
                }
                Ok(roads)
            },
        )
        .unwrap();
        let mut hash = Sha256::new();
        hash.update(roads.side.to_le_bytes());
        for (i, path) in roads.paths.iter().enumerate() {
            hash.update((i as u32).to_le_bytes());
            hash.update(1f64.to_le_bytes());
            hash.update((path.len() as u32).to_le_bytes());
            for p in path.iter().flatten() {
                hash.update(p.to_le_bytes());
            }
        }
        let total: usize = roads.paths.iter().map(Vec::len).sum();
        assert_eq!(
            (roads.side, roads.paths.len(), total),
            (case.raw.side, case.raw.roads, case.raw.points)
        );
        assert_eq!(hex(&hash.finalize()), case.raw.sha256, "seed {}", case.seed);
        if let Some(sample) = case.saved {
            let saved = roads.saved_roads(sample.minimum.unwrap()).unwrap();
            let mut hash = Sha256::new();
            hash.update(roads.side.to_le_bytes());
            for (key, road) in &saved {
                hash.update(key.to_le_bytes());
                hash.update(road.weight.to_le_bytes());
                hash.update((road.points.len() as u32).to_le_bytes());
                for p in road.points.iter().flatten() {
                    hash.update(p.to_le_bytes());
                }
            }
            let total: usize = saved.values().map(|r| r.points.len()).sum();
            assert_eq!((saved.len(), total), (sample.roads, sample.points));
            assert_eq!(
                hex(&hash.finalize()),
                sample.sha256,
                "saved roads {}",
                case.seed
            );
        }
    }
}

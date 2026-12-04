use std::{collections::BTreeMap, fmt::Write};

use anyhow::Result;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::*;
use crate::vanilla::{
    TerrainStage,
    population::tests::population_digest,
    story::cave,
    tests::{hex, tile_digest},
};

#[derive(Deserialize)]
struct Reference {
    custom_tiles: Option<Custom>,
    population: Option<Population>,
}

#[derive(Deserialize)]
struct Custom {
    tiles_reserved_sha256: String,
    entities: usize,
    entities_sha256: String,
    next_word: u32,
}

#[derive(Deserialize)]
struct Population {
    rooms: usize,
    entities: usize,
    sha256: String,
    next_word: u32,
}

#[test]
fn cave_room_tiles_and_ordinary_population_match_native_from_seed() -> Result<()> {
    let cases: BTreeMap<u32, Reference> =
        serde_json::from_str(include_str!("../../../../tests/fixtures/cave-763928.json"))?;
    for seed in [12346, 318735] {
        let custom = cases[&seed].custom_tiles.as_ref().unwrap();
        let ordinary = cases[&seed].population.as_ref().unwrap();
        cave::with_terrain(seed, |story, _, terrain, rng| {
            let mut map = terrain.bake(seed, TerrainStage::Connected, rng);
            let entities = set_tiles(story, terrain, &mut map, rng)?;
            let packed: Vec<_> = map
                .tiles
                .iter()
                .zip(&map.tiledata)
                .map(|(tile, flags)| tile * 2 + ((flags >> 14) & 1))
                .collect();
            assert_eq!(
                tile_digest(&packed),
                custom.tiles_reserved_sha256,
                "room tiles and occupancy for {seed}"
            );
            let mut rows = String::new();
            for e in &entities {
                writeln!(rows, "{}\t{:.2}\t{:.2}", e.prefab, e.x, e.z)?;
            }
            assert_eq!(entities.len(), custom.entities);
            assert_eq!(hex(&Sha256::digest(rows)), custom.entities_sha256);
            assert_eq!(rng.next_word(), custom.next_word);
            Ok(())
        })?;

        let mut rng = WorldRng::for_world(seed);
        let story = cave::with_rng(seed, &mut rng)?;
        cave::with_population(&story, &mut rng, &|| Ok(()), |_, _, _, rooms, _, rng| {
            let (count, digest) = population_digest(&rooms)?;
            assert_eq!(rooms.len(), ordinary.rooms);
            assert_eq!(count, ordinary.entities);
            assert_eq!(digest, ordinary.sha256, "ordinary cave rooms for {seed}");
            assert_eq!(rng.next_word(), ordinary.next_word);
            Ok(())
        })?;
    }
    Ok(())
}

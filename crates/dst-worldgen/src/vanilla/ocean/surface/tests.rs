use std::{collections::BTreeMap, fmt::Write};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::*;
use crate::vanilla::tests::{hex, tile_digest};

#[derive(Deserialize)]
struct Reference {
    ocean_surface: BTreeMap<u32, Sample>,
}

#[derive(Deserialize)]
struct Sample {
    tiles: String,
    tiledata: String,
    nodeids: String,
    topology: String,
    next_word: u32,
    entities: Option<EntitySample>,
}

#[derive(Deserialize, PartialEq, Eq, Debug)]
struct EntitySample {
    groups: usize,
    count: usize,
    sha256: String,
}

fn entity_digest(surface: &OceanSurface) -> EntitySample {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for entity in surface.entities() {
        groups.entry(entity.prefab).or_default().push(entity);
    }
    let mut rows = String::new();
    let mut count = 0;
    for (&name, entities) in &groups {
        for e in entities {
            let mut properties = serde_json::Value::Object(e.properties.clone());
            properties.sort_all_objects();
            writeln!(
                rows,
                "{name}\t{:016x}\t{:016x}\t{properties}",
                e.x.to_bits(),
                e.z.to_bits()
            )
            .unwrap();
            count += 1;
        }
    }
    EntitySample {
        groups: groups.len(),
        count,
        sha256: hex(&Sha256::digest(rows)),
    }
}

#[test]
fn stock_seeds_reach_the_native_ocean_and_docks() {
    let reference: Reference = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native-763928.json"
    ))
    .unwrap();
    for (seed, sample) in reference.ocean_surface {
        with_population(seed, usize::MAX, true, |mut map, rooms, swaps, rng| {
            let (prefill, water) = populate_water(&mut map, swaps, rng)?;
            super::super::population::assert_native_ordinary(seed, &water, rng);
            let surface = finish_docks(map, rooms, prefill, water, rng)?;
            assert_eq!(
                tile_digest(&surface.map.tiles),
                sample.tiles,
                "ocean seed {seed}"
            );
            assert_eq!(
                tile_digest(&surface.map.tiledata),
                sample.tiledata,
                "packed ground {seed}"
            );
            let ground = surface.map.ground.as_ref().unwrap();
            assert_eq!(
                tile_digest(&ground.node_id_tiles),
                sample.nodeids,
                "ocean room IDs {seed}"
            );
            let mut topology = ground.topology.clone().unwrap();
            topology.sort_all_objects();
            assert_eq!(
                hex(&Sha256::digest(serde_json::to_vec(&topology).unwrap())),
                sample.topology,
                "ocean topology {seed}"
            );
            assert_eq!(
                rng.clone().next_word(),
                sample.next_word,
                "post-docks word {seed}"
            );
            if let Some(entities) = sample.entities {
                assert_eq!(
                    entity_digest(&surface),
                    entities,
                    "native entity groups {seed}"
                );
            }
            Ok(())
        })
        .unwrap();
    }
}

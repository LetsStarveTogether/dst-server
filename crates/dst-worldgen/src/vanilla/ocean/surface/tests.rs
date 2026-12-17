use std::collections::BTreeMap;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::*;
use crate::vanilla::tests::{SMALL_SURFACE, entity_rows_digest, hex, native_fixture, tile_digest};
use crate::{GridLayer, Layer, MapFields, MapStage, vanilla::surface_map};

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
    let (groups, count, sha256) = entity_rows_digest(groups);
    EntitySample {
        groups,
        count,
        sha256,
    }
}

#[test]
fn ocean_projection_keeps_every_prefab_in_spawn_order() -> Result<()> {
    let surface = surface_ocean(81_731, false)?;
    let mut expected = BTreeMap::<_, Vec<_>>::new();
    for entity in surface.entities() {
        expected
            .entry(entity.prefab)
            .or_default()
            .push([entity.x, entity.z]);
    }
    let mut fields = MapFields {
        prefabs: expected.keys().map(|name| name.to_string()).collect(),
        grids: [GridLayer::NodeIdTileMap].into(),
        ..Default::default()
    };
    let map = surface.into_terrain().into_map(&fields)?;
    assert_eq!(map.origin.stage, MapStage::AfterOceanPopulation);
    for (prefab, positions) in expected {
        let Layer::Present(group) = &map.entities[prefab] else {
            panic!("missing {prefab}");
        };
        assert_eq!(group.len(), positions.len(), "{prefab}");
        assert!(group.iter().map(|e| [e.x, e.z]).eq(positions), "{prefab}");
    }
    fields.topology = true;
    let full = surface_map(81_731, TerrainStage::Ocean, &fields)?;
    assert!(map.hermit_island.is_some());
    assert_eq!(map.hermit_island, full.hermit_island);
    let Layer::Present(topology) = full.topology else {
        panic!("missing ocean topology");
    };
    assert_eq!(map.grid_node_ids.as_ref(), Some(&topology["ids"]));
    assert_eq!(map.grids, full.grids);
    assert_eq!(map.entities, full.entities);
    Ok(())
}

#[test]
fn stock_seeds_reach_the_native_ocean_and_docks() {
    let reference: Reference = native_fixture();
    for (seed, sample) in reference.ocean_surface {
        with_population(
            seed,
            &SMALL_SURFACE,
            usize::MAX,
            true,
            &|| Ok(()),
            |mut map, rooms, swaps, rng| {
                let (prefill, water) = populate_water(&mut map, swaps, rng)?;
                super::super::population::assert_native_ordinary(seed, &water, rng);
                let surface = finish_docks(map, rooms, prefill, water, rng)?;
                if let Some(entities) = sample.entities {
                    assert_eq!(
                        entity_digest(&surface),
                        entities,
                        "native entity groups {seed}"
                    );
                }
                let map = surface.into_terrain();
                assert_eq!(tile_digest(&map.tiles), sample.tiles, "ocean seed {seed}");
                assert_eq!(
                    tile_digest(&map.tiledata),
                    sample.tiledata,
                    "packed ground {seed}"
                );
                let ground = map.ground.unwrap();
                assert_eq!(
                    tile_digest(&ground.node_id_tiles),
                    sample.nodeids,
                    "ocean room IDs {seed}"
                );
                let mut topology = ground.topology.unwrap();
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
                Ok(())
            },
        )
        .unwrap();
    }
}

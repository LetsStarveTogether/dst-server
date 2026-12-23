use std::{collections::BTreeMap, fmt::Write};

use anyhow::Result;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::vanilla::{
    story::{PopulatedRoom, with_population},
    tests::{SMALL_SURFACE, hex},
};

#[derive(Deserialize)]
struct Reference {
    population: Vec<Sample>,
}

#[derive(Deserialize)]
struct Sample {
    seed: u32,
    rooms: usize,
    entities: usize,
    sha256: String,
    next_word: u32,
    density_sha256: Option<String>,
}

#[test]
fn terrain_filters_apply_before_weighted_selection() {
    for (tile, allowed, excluded) in [
        (3, "molehill", "rabbithole"),
        (4, "red_mushroom", "flower"),
        (8, "green_mushroom", "flower"),
        (31, "grass", "blue_mushroom"),
        (43, "depleted_grass", "grass"),
    ] {
        let choices = super::Choices::on_tile_entries([(allowed, 1.0), (excluded, 1.0)], tile);
        for roll in [0.0, 1.0] {
            assert_eq!(choices.pick(&mut || roll), Some(allowed));
        }
    }
}

#[test]
fn whole_population_matches_native_order_counts_positions_and_next_word() -> Result<()> {
    let reference: Reference = crate::vanilla::tests::native_fixture();
    for sample in reference.population {
        with_population(
            sample.seed,
            &SMALL_SURFACE,
            usize::MAX,
            false,
            &|| Ok(()),
            |map, rooms, _, rng| {
                crate::vanilla::postpopulate::tests::check_land_proxies(&map, &rooms);
                assert_eq!(rng.next_word(), sample.next_word, "seed {}", sample.seed);
                assert_eq!(rooms.len(), sample.rooms);
                if let Some(reference) = &sample.density_sha256 {
                    let densities: BTreeMap<_, _> = rooms
                        .iter()
                        .filter_map(|r| Some((&r.room, r.densities.as_ref()?)))
                        .collect();
                    let mut rows = String::new();
                    for (room, entries) in densities {
                        writeln!(rows, "ROOM\t{room}")?;
                        for (prefab, amount) in entries {
                            writeln!(rows, "{prefab}\t{:016x}", amount.to_bits())?;
                        }
                    }
                    assert_eq!(
                        hex(&Sha256::digest(rows)),
                        *reference,
                        "native densities for {}",
                        sample.seed
                    );
                }
                let (count, digest) = population_digest(&rooms)?;
                assert_eq!(count, sample.entities);
                assert_eq!(digest, sample.sha256, "seed {}", sample.seed);
                Ok(())
            },
        )?;
    }
    Ok(())
}

pub(in crate::vanilla) fn population_digest(rooms: &[PopulatedRoom]) -> Result<(usize, String)> {
    let mut rows = String::new();
    let mut count = 0;
    for room in rooms {
        writeln!(rows, "ROOM\t{}\t{}", room.room, room.points)?;
        for entity in &room.entities {
            write!(
                rows,
                "ENTITY\t{}\t{:.2}\t{:.2}\t",
                entity.prefab, entity.x, entity.z
            )?;
            if let Some(data) = entity.properties.get("data") {
                writeln!(rows, "{}", data.pointer("/growable/stage").unwrap_or(data))?;
            } else {
                rows.push_str("-\n");
            }
            count += 1;
        }
    }
    Ok((count, hex(&Sha256::digest(rows))))
}

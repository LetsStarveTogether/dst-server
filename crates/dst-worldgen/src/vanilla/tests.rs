use std::{collections::BTreeMap, fmt::Write};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::*;

#[derive(Deserialize)]
struct Reference {
    target_build: u32,
    rng: Vec<RngSample>,
    cases: BTreeMap<String, MapSample>,
    held_out: MapSample,
    selection_settings: BTreeMap<String, MapSample>,
}

#[derive(Deserialize)]
struct RngSample {
    seed: u32,
    unit: Vec<f64>,
    integer_1_10: Vec<usize>,
}

#[derive(Deserialize)]
struct MapSample {
    seed: u32,
    preset: String,
    overrides: Options,
    prefab_swaps: [String; 3],
    tasks: Vec<ObservedTask>,
    next_unit: Option<f64>,
}

#[derive(Deserialize)]
struct Options {
    task_set: Option<TaskSet>,
    #[serde(default)]
    prefabswaps_start: StartingVariety,
}

#[derive(Deserialize)]
struct ObservedTask {
    id: String,
    random_set_pieces: Vec<String>,
    set_pieces: Vec<String>,
}

pub(super) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

pub(super) fn tile_digest(tiles: &[u16]) -> String {
    let mut hash = Sha256::new();
    for tile in tiles {
        hash.update(tile.to_le_bytes());
    }
    hex(&hash.finalize())
}

pub(super) fn native_fixture<T: serde::de::DeserializeOwned>() -> T {
    serde_json::from_str(include_str!("../../tests/fixtures/native-763928.json")).unwrap()
}

pub(super) fn cave_fixture<T: serde::de::DeserializeOwned>() -> T {
    serde_json::from_str(include_str!("../../tests/fixtures/cave-763928.json")).unwrap()
}

pub(super) fn entity_rows_digest<'a>(
    groups: impl IntoIterator<Item = (&'a str, impl IntoIterator<Item = &'a GroundEntity>)>,
) -> (usize, usize, String) {
    let mut rows = String::new();
    let mut group_count = 0;
    let mut count = 0;
    for (name, entities) in groups {
        group_count += 1;
        for entity in entities {
            let mut properties = serde_json::Value::Object(entity.properties.clone());
            properties.sort_all_objects();
            writeln!(
                rows,
                "{name}\t{:016x}\t{:016x}\t{properties}",
                entity.x.to_bits(),
                entity.z.to_bits()
            )
            .unwrap();
            count += 1;
        }
    }
    (group_count, count, hex(&Sha256::digest(rows)))
}

fn reference() -> Reference {
    native_fixture()
}

#[test]
fn game_lua_random_stream() {
    let reference = reference();
    assert_eq!(reference.target_build, GAME_BUILD);
    for sample in reference.rng {
        let mut rng = WorldRng::seeded(sample.seed);
        for expected in sample.unit {
            assert_eq!(
                rng.unit().to_bits(),
                expected.to_bits(),
                "seed {}",
                sample.seed
            );
        }
        let mut rng = WorldRng::seeded(sample.seed);
        for expected in sample.integer_1_10 {
            assert_eq!(rng.index(10).unwrap() + 1, expected, "seed {}", sample.seed);
        }
    }
}

#[test]
fn native_tasks_layouts_and_continuation() {
    let reference = reference();
    for (name, sample) in reference
        .cases
        .into_iter()
        .chain([("held_out".into(), reference.held_out)])
        .chain(reference.selection_settings)
    {
        let default_set = match sample.preset.as_str() {
            "SURVIVAL_TOGETHER" => TaskSet::Forest,
            "DST_CAVE" => TaskSet::Cave,
            preset => panic!("unexpected test preset {preset}"),
        };
        let set = sample.overrides.task_set.unwrap_or(default_set);
        let variety = sample.overrides.prefabswaps_start;
        let selection = choose_tasks(sample.seed, set, variety).unwrap();
        let PrefabSwaps {
            grass,
            twigs,
            berries,
        } = selection.prefab_swaps;
        assert_eq!([grass, twigs, berries], sample.prefab_swaps, "{name}");
        let expected: Vec<_> = sample.tasks.iter().map(|task| task.id.as_str()).collect();
        assert_eq!(selection.tasks, expected, "{name}");
        let mut rng = WorldRng::for_world(sample.seed);
        let layout = layouts::select_layouts(sample.seed, set, variety, &mut rng).unwrap();
        if let Some(next) = sample.next_unit {
            assert_eq!(rng.unit().to_bits(), next.to_bits(), "{name}");
        }
        assert_eq!(layout.tasks.len(), sample.tasks.len(), "{name}");
        for (task, expected) in layout.tasks.iter().zip(&sample.tasks) {
            assert_eq!(task.id, expected.id, "{name}");
            assert_eq!(
                task.random_set_pieces, expected.random_set_pieces,
                "{name}: {}",
                task.id
            );
            assert_eq!(task.set_pieces, expected.set_pieces, "{name}: {}", task.id);
        }
    }
}

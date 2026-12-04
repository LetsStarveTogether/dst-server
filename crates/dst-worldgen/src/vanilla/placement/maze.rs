//! Positioned cave layouts from map/maze_layouts.lua in build 763928.
use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::{Context, Result, bail};

use super::{Direction, authored, orient};
use crate::vanilla::{GroundEntity, PrefabSwaps, SurfaceTerrain, WorldRng, table::LuaTable};

static FAMILIES: LazyLock<BTreeMap<&str, BTreeMap<&str, authored::Asset>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("maze-763928.json")).expect("invalid authored maze layouts")
});

fn cell(exits: i32) -> Result<(&'static str, Direction)> {
    use Direction::*;
    Ok(match exits {
        1 => ("one", North),
        2 => ("one", East),
        3 => ("two", North),
        4 => ("one", South),
        5 => ("long", North),
        6 => ("two", East),
        7 => ("three", North),
        8 => ("one", West),
        9 => ("two", West),
        10 => ("long", East),
        11 => ("three", West),
        12 => ("two", South),
        13 => ("three", South),
        14 => ("three", East),
        15 => ("four", North),
        _ => bail!("invalid cave maze exit mask {exits}"),
    })
}

fn copied_keys(keys: &[&'static str]) -> Vec<&'static str> {
    let mut literal = LuaTable::with_capacity(keys.len());
    for &key in keys {
        literal.insert_new(key, ());
    }
    let mut copied = LuaTable::new();
    for (key, ()) in literal.entries() {
        copied.insert_new(key, ());
    }
    copied.entries().map(|(key, ())| key).collect()
}

pub(super) fn area_keys(family: &str) -> &'static [&'static str] {
    static RUINS: LazyLock<Vec<&str>> = LazyLock::new(|| copied_keys(&["rubble", "debris"]));
    static ARCHIVE: LazyLock<Vec<&str>> = LazyLock::new(|| {
        copied_keys(&[
            "creature_area",
            "archive_sound_area",
            "archive_cookpot_area",
            "mothden_area_low",
            "mothden_area_high",
        ])
    });
    if family.starts_with("archive_") {
        &ARCHIVE
    } else if family.starts_with("room_")
        || family.starts_with("pit_")
        || family.starts_with("atrium_")
    {
        &RUINS
    } else {
        &[]
    }
}

pub(super) fn is_area(family: &str, marker: &str) -> bool {
    area_keys(family).contains(&marker)
}

pub(super) fn choose_area(
    marker: &str,
    area: f64,
    rng: &mut WorldRng,
) -> Result<Vec<&'static str>> {
    let (name, chance) = match marker {
        "rubble" => return Ok(vec![]),
        "debris" => {
            let count = (0.25 * area) as usize;
            for _ in 0..count {
                rng.index(1)?;
            }
            return Ok(vec!["rocks"; count]);
        }
        "creature_area" => ("archive_centipede_husk", 0.2),
        "archive_sound_area" => ("archive_ambient_sfx", 0.5),
        "mothden_area_low" => ("dustmothden", 0.08),
        "mothden_area_high" => ("dustmothden", 0.25),
        _ => unreachable!("fixed-position archive cookpots use their own entity data"),
    };
    Ok((rng.unit() < chance).then_some(name).into_iter().collect())
}

/// Choose a stock maze family, expand its areas, orient it and apply its positioned tiles.
pub(in crate::vanilla) fn apply_positioned(
    candidates: &[&str],
    exit_mask: i32,
    origin: [i32; 2],
    swaps: &PrefabSwaps,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
) -> Result<Vec<GroundEntity>> {
    let selected = candidates[rng.index(candidates.len())?];
    let (&name, variants) = FAMILIES
        .get_key_value(selected)
        .with_context(|| format!("unknown cave maze layout {selected}"))?;
    let (shape, direction) = cell(exit_mask)?;
    let asset = variants
        .get(shape)
        .with_context(|| format!("cave maze layout {name} has no {shape} cell"))?;
    let mut draft = authored::draft(name, asset, swaps, rng)?;
    draft.spec.force_rotation = Some(direction);
    let layout = orient(draft.name, draft.spec, draft.entities, rng, true)?;
    Ok(layout.install_positioned(map, origin))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vanilla::{TerrainStage, tests::hex};
    use serde_json::Value;
    use sha2::{Digest, Sha256};

    #[test]
    fn positioned_maze_layouts_match_native_tiles_reservations_entities_and_next_word() -> Result<()>
    {
        let swaps = PrefabSwaps {
            grass: "regular grass",
            twigs: "regular twigs",
            berries: "regular berries",
        };
        let mut all = Sha256::new();
        // Stock obj_layout.Place({7,11}, exits, add_fn, {family}) on build 763928.
        for (&family, shapes) in &*FAMILIES {
            for seed in [17, 317] {
                for mask in 1..=15 {
                    if shapes.len() == 1 && !matches!(mask, 1 | 2 | 4 | 8) {
                        continue;
                    }
                    let mut map = SurfaceTerrain {
                        seed,
                        stage: TerrainStage::Ground,
                        side: 32,
                        tiles: vec![0; 1024],
                        tiledata: vec![0; 1024],
                        ground: None,
                        populated_rooms: None,
                        ocean_entities: None,
                    };
                    let mut rng = WorldRng::seeded(seed);
                    let entities =
                        apply_positioned(&[family], mask, [7, 11], &swaps, &mut map, &mut rng)?;
                    let mut hash = Sha256::new();
                    hash.update(family);
                    hash.update([0]);
                    hash.update(seed.to_le_bytes());
                    hash.update([mask as u8]);
                    for v in map.tiles.into_iter().chain(map.tiledata) {
                        hash.update(v.to_le_bytes());
                    }
                    for e in entities {
                        hash.update(e.prefab);
                        hash.update([0]);
                        hash.update(e.x.to_le_bytes());
                        hash.update(e.z.to_le_bytes());
                        let mut props = Value::Object(e.properties);
                        props.sort_all_objects();
                        hash.update(props.to_string());
                        hash.update([0]);
                    }
                    hash.update(rng.next_word().to_le_bytes());
                    all.update(hash.finalize());
                }
            }
        }
        assert_eq!(
            hex(&all.finalize()),
            "60d4ce46299ba9df7c35c2a17cc0c9fd73778331c948b4c6fe35e7531dcf98c3"
        );
        Ok(())
    }
}

//! Expand the stock surface's spawner entities after ocean population and docks.
use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Result, ensure};

use super::{
    GroundEntity,
    geometry::points::invalid_tile,
    ocean::{COASTAL, ROUGH, SWELL, ocean},
    table::LuaTable,
};

struct Bunch {
    prefab: &'static str,
    count: [u16; 2],
    radius: f64,
    spacing: f64,
    tiles: &'static [u16],
}

// Source declaration order of map/bunches.lua. An empty BunchBlockers list is standard.
const RULES: [(&str, Bunch); 7] = [
    (
        "seastack_spawner_swell",
        Bunch {
            prefab: "seastack",
            count: [30, 50],
            radius: 50.0,
            spacing: 8.0,
            tiles: &[SWELL],
        },
    ),
    (
        "seastack_spawner_rough",
        Bunch {
            prefab: "seastack",
            count: [15, 25],
            radius: 30.0,
            spacing: 4.0,
            tiles: &[ROUGH],
        },
    ),
    (
        "saltstack_spawner_rough",
        Bunch {
            prefab: "saltstack",
            count: [6, 9],
            radius: 12.0,
            spacing: 5.0,
            tiles: &[ROUGH],
        },
    ),
    (
        "wobster_den_spawner_shore",
        Bunch {
            prefab: "wobster_den",
            count: [4, 5],
            radius: 12.0,
            spacing: 3.0,
            tiles: &[COASTAL],
        },
    ),
    (
        "waterplant_spawner_rough",
        Bunch {
            prefab: "waterplant",
            count: [8, 15],
            radius: 30.0,
            spacing: 7.0,
            tiles: &[ROUGH, SWELL],
        },
    ),
    (
        "rubble1",
        Bunch {
            prefab: "rock1",
            count: [1000, 1000],
            radius: 25.0,
            spacing: 3.0,
            tiles: &[4],
        },
    ),
    (
        "rubble2",
        Bunch {
            prefab: "cavein_boulder",
            count: [500, 500],
            radius: 25.0,
            spacing: 2.0,
            tiles: &[4],
        },
    ),
];

static ORDERED_RULES: LazyLock<Vec<(&'static str, &'static Bunch)>> = LazyLock::new(|| {
    let mut rules = LuaTable::with_capacity(RULES.len());
    for (name, rule) in &RULES {
        rules.insert_new(*name, rule);
    }
    rules.entries().collect()
});

/// Add off-grid entities to their prefab groups. Spawners stay in their existing groups.
/// Coordinates and shared RNG follow BunchSpawnerRun on the 763928 unmodded surface.
pub fn populate_bunches(
    side: u32,
    tiles: &[u16],
    groups: &mut BTreeMap<&'static str, Vec<GroundEntity>>,
    mut next_unit: impl FnMut() -> f64,
) -> Result<()> {
    ensure!(
        u64::from(side).pow(2) == tiles.len() as u64,
        "bunch tile grid dimensions do not match"
    );
    let mut placed_xy = Vec::new();
    for &(spawner, rule) in ORDERED_RULES.iter() {
        let Some(markers) = groups.get(spawner) else {
            continue;
        };
        let spacing_sq = rule.spacing * rule.spacing;
        let mut added = Vec::new();
        for marker in markers {
            placed_xy.clear();
            let [min, max] = rule.count;
            let count = u32::from(min) + (next_unit() * f64::from(max - min + 1)) as u32;
            for _ in 0..count {
                let [x, z] =
                    choose_point(marker, rule.radius, spacing_sq, &placed_xy, &mut next_unit);
                // World units to tile centre. The game tests the tile only after spacing retries.
                let [tx, tz] =
                    [x, z].map(|v| (f64::from(side) / 2.0 + 0.5 + v / 4.0).floor() as i32);
                let edge = side as i32 - 4;
                if tx <= 4 || tz <= 4 || tx >= edge || tz >= edge {
                    continue;
                }
                let at = |x: i32, z: i32| tiles[z as usize * side as usize + x as usize];
                if !rule.tiles.contains(&at(tx, tz)) {
                    continue;
                }
                let prefab = if rule.prefab == "wobster_den" {
                    let Some(den) = shore_den(tx, tz, at) else {
                        continue;
                    };
                    den
                } else {
                    rule.prefab
                };
                placed_xy.push([x, z]);
                added.push(GroundEntity {
                    prefab,
                    x,
                    z,
                    properties: Default::default(),
                });
            }
        }
        for entity in added {
            groups.entry(entity.prefab).or_default().push(entity);
        }
    }
    Ok(())
}

fn choose_point(
    marker: &GroundEntity,
    radius: f64,
    spacing_sq: f64,
    placed: &[[f64; 2]],
    next: &mut impl FnMut() -> f64,
) -> [f64; 2] {
    // On the twentieth try the original accepts the position even if it overlaps this bunch.
    let mut tries = 0;
    loop {
        tries += 1;
        let r = next().powf(0.8) * radius;
        let mut dx = next() * r;
        let mut dz = (r * r - dx * dx).sqrt();
        if next() > 0.5 {
            dx = -dx;
        }
        if next() > 0.5 {
            dz = -dz;
        }
        let x = marker.x + dx;
        let z = marker.z + dz;
        if tries == 20
            || placed.iter().all(|&[px, pz]| {
                let (dx, dz) = (x - px, z - pz);
                dx * dx + dz * dz >= spacing_sq
            })
        {
            return [x, z];
        }
    }
}

fn shore_den(x: i32, z: i32, tile_at: impl Fn(i32, i32) -> u16) -> Option<&'static str> {
    // First qualifying tile in the authored scan wins; ROCKY is shared by both shores.
    for dz in [4, 0, -4] {
        for dx in [-4, 0, 4] {
            let tile = tile_at(x + dx, z + dz);
            if invalid_tile(tile) || tile == 3 {
                continue;
            }
            if matches!(tile, 42..=44) {
                return Some("moonglass_wobster_den");
            }
            if !ocean(tile) {
                return Some("wobster_den");
            }
        }
    }
    None
}

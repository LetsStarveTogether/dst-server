use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};

use super::{Grid, ocean};
use crate::vanilla::{GroundEntity, SurfaceTerrain, rng::WorldRng, table::LuaTable};

const DOCK: u16 = 263;
type Point = [i64; 2];
const CARDINAL: [Point; 4] = [[1, 0], [-1, 0], [0, 1], [0, -1]];
const NEIGHBOURS: [Point; 8] = [
    [1, -1],
    [1, 0],
    [1, 1],
    [0, -1],
    [0, 1],
    [-1, -1],
    [-1, 0],
    [-1, 1],
];

/// Grow the docks from the three markers in the MonkeyIsland static layout.
pub(in crate::vanilla) fn generate_monkey_docks(
    map: &mut SurfaceTerrain,
    markers: &[GroundEntity],
    rng: &mut WorldRng,
) -> Result<Vec<GroundEntity>> {
    let group = |name| markers.iter().filter(move |e| e.prefab == name);
    let mut directions = group("monkeyisland_direction");
    let mut safety = group("monkeyisland_dockgen_safeareacenter");
    let mut added = Vec::new();
    for center in group("monkeyisland_center") {
        let direction = directions
            .next()
            .context("monkey island has no direction marker")?;
        let safe = safety
            .next()
            .context("monkey island has no dock area marker")?;
        let dimension = |key| {
            safe.properties
                .get("data")
                .and_then(|v| v.get(key))
                .and_then(Value::as_f64)
                .with_context(|| format!("monkey island dock area has no {key}"))
        };
        let side = i64::from(map.side);
        let to_grid =
            |value: f64| ((value + 2.0 + (4 * side) as f64 / 2.) / 4.).abs().floor() as i64;
        let center_grid = [to_grid(center.x), to_grid(center.z)];
        let mut docks = Docks {
            grid: Grid {
                width: side,
                height: side,
                tiles: &mut map.tiles,
            },
            flags: &mut map.tiledata,
            rng,
            entities: &mut added,
            area: [to_grid(safe.x), to_grid(safe.z)],
            half_size: [dimension("width")? / 2., dimension("height")? / 2.],
            facing: if center.x.floor() == direction.x.floor() {
                [0, if center.z > direction.z { 1 } else { -1 }]
            } else {
                [if center.x > direction.x { 1 } else { -1 }, 0]
            },
            endpoints: LuaTable::new(),
        };
        docks.generate(center_grid)?;
    }
    Ok(added)
}

struct Docks<'a> {
    grid: Grid<'a>,
    flags: &'a mut [u16],
    rng: &'a mut WorldRng,
    entities: &'a mut Vec<GroundEntity>,
    area: Point,
    half_size: [f64; 2],
    facing: Point,
    endpoints: LuaTable<u32, bool>,
}

fn offset([x, z]: Point, [dx, dz]: Point) -> Point {
    [x + dx, z + dz]
}

fn spawn(prefab: &'static str, [x, z]: [f64; 2], data: Option<Value>) -> GroundEntity {
    let properties = data.map_or_else(Map::new, |data| Map::from_iter([("data".to_owned(), data)]));
    GroundEntity {
        prefab,
        x,
        z,
        properties,
    }
}

impl Docks<'_> {
    fn get(&self, [x, z]: Point) -> u16 {
        self.grid.get(x, z)
    }

    fn world(&self, [x, z]: Point) -> [f64; 2] {
        [
            (x as f64 - self.grid.width as f64 / 2.) * 4.,
            (z as f64 - self.grid.height as f64 / 2.) * 4.,
        ]
    }

    fn register(&mut self, p: Point, undertile: &'static str) {
        let i = self
            .grid
            .index(p[0], p[1])
            .expect("dock is on an ocean tile");
        self.grid.tiles[i] = DOCK;
        self.flags[i] &= !0x4000;
        self.entities.push(spawn(
            "dock_tile_registrator",
            self.world(p),
            Some(json!({ "undertile": undertile })),
        ));
    }

    fn generate(&mut self, center: Point) -> Result<()> {
        let mut starts = Vec::new();
        for _ in 0..14 {
            let mut p = offset(
                center,
                [self.rng.index(9)? as i64 - 4, self.rng.index(9)? as i64 - 4],
            );
            let on_x = self.rng.unit() > 0.5;
            let sign = if self.rng.unit() > 0.5 { 1 } else { -1 };
            let delta = if on_x { [sign, 0] } else { [0, sign] };
            while !ocean(self.get(p)) {
                ensure!(
                    self.grid.index(p[0], p[1]).is_some(),
                    "monkey island dock has no path to the ocean"
                );
                p = offset(p, delta);
            }
            if CARDINAL
                .iter()
                .any(|&step| self.get(offset(p, step)) == DOCK)
            {
                continue;
            }
            self.register(p, "OCEAN_COASTAL_SHORE");
            starts.push((p, delta));
        }
        for (p, delta) in starts {
            self.branch(p, delta, [8., 14.], [0.25; 2])?;
        }
        // Posts and cannons consume RNG in the hash traversal order of the game's sparse DataGrid.
        let endpoints = std::mem::replace(&mut self.endpoints, LuaTable::new());
        for (index, endpoint) in endpoints.entries() {
            let i = i64::from(index);
            let p = [i % self.grid.width, i / self.grid.width];
            let world = self.world(p);
            for [dx, dz] in CARDINAL {
                if self.rng.unit() < 0.4 && ocean(self.get(offset(p, [dx, dz]))) {
                    self.entities.push(spawn(
                        "dock_woodposts",
                        [world[0] + dx as f64 * 1.8, world[1] + dz as f64 * 1.8],
                        None,
                    ));
                }
            }
            if endpoint
                && self.rng.unit() <= 0.75
                && NEIGHBOURS
                    .iter()
                    .filter(|&&d| ocean(self.get(offset(p, d))))
                    .count()
                    >= 7
            {
                self.entities.push(spawn(
                    "boat_cannon",
                    world,
                    Some(json!({ "autogenerated": true })),
                ));
            }
        }
        Ok(())
    }

    fn branch(
        &mut self,
        mut p: Point,
        delta: Point,
        lengths: [f64; 2],
        mut chance: [f64; 2],
    ) -> Result<()> {
        if lengths[0] < 1. {
            return Ok(());
        }
        let low = lengths[0] as usize;
        let length = low + self.rng.index(lengths[1] as usize - low + 1)?;
        if delta[0] * self.facing[0] + delta[1] * self.facing[1] < 0 {
            return Ok(());
        }
        let [dx, dz] = delta;
        let key = |p: Point, width: i64| (p[1] * width + p[0]) as u32;
        for _ in 0..length {
            p = offset(p, delta);
            if (0..2).any(|i| (p[i] - self.area[i]).abs() as f64 >= self.half_size[i])
                || !ocean(self.get(p))
                || NEIGHBOURS.iter().any(|&step| {
                    let tile = self.get(offset(p, step));
                    tile != DOCK && !ocean(tile)
                })
            {
                return Ok(());
            }
            self.register(p, "OCEAN_COASTAL");
            self.endpoints.insert_new(key(p, self.grid.width), false);
            let roll = self.rng.unit() - 0.06;
            let prefab = if roll <= 0. {
                Some("monkeyhut")
            } else if roll - 0.03 <= 0. {
                Some("pirate_flag_pole")
            } else {
                None
            };
            if let Some(prefab) = prefab {
                let position = self
                    .world(p)
                    .map(|v| v + (self.rng.unit() * 2. * 1.8 - 1.8));
                self.entities.push(spawn(prefab, position, None));
            }
            let shorter = lengths.map(|v| v - v / 3.);
            for (i, sign) in [1, -1].into_iter().enumerate() {
                if self.rng.unit() < chance[i] {
                    self.branch(
                        p,
                        [dz.abs() * sign, dx.abs() * sign],
                        shorter,
                        chance.map(|v| v / 2.),
                    )?;
                    chance[i] -= 0.05;
                }
            }
        }
        self.endpoints.insert(key(p, self.grid.width), true);
        Ok(())
    }
}

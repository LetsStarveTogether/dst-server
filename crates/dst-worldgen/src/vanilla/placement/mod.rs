//! Prepare the ground and prefabs in stock layouts.
mod areas;
mod authored;
mod boons;
pub(in crate::vanilla) mod maze;
mod ocean;
#[cfg(test)]
mod ocean_tests;
mod procedural;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{GroundEntity, PrefabSwaps, SurfaceTerrain, WorldRng};

/// Named ground and ocean layout definitions.
pub fn supported_layouts() -> impl Iterator<Item = &'static str> {
    authored::names().chain(procedural::NAMES.iter().copied())
}

pub(super) fn prepare_layout(
    name: &str,
    swaps: &PrefabSwaps,
    rng: &mut WorldRng,
) -> Result<PreparedLayout> {
    if procedural::NAMES.contains(&name) {
        procedural::prepare(name, rng)
    } else {
        prepare_authored_layout(name, swaps, rng)?.reserve(rng)
    }
}

pub(in crate::vanilla) use authored::prepare as prepare_authored_layout;

/// Prefabs expanded in Lua table order before a placement site or direction is chosen.
pub(in crate::vanilla) struct LayoutDraft {
    pub name: &'static str,
    pub entities: Vec<LayoutEntity>,
    spec: LayoutSpec<'static>,
}

impl LayoutDraft {
    pub fn side(&self) -> u32 {
        self.spec.side
    }

    fn reserve(self, rng: &mut WorldRng) -> Result<PreparedLayout> {
        prepare_objects(self.name, self.spec, self.entities, rng)
    }

    /// Each successful ocean placement chooses a fresh direction for this same prefab list.
    pub fn positioned(&self, rng: &mut WorldRng) -> Result<PreparedLayout> {
        orient(self.name, self.spec, self.entities.clone(), rng, true)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LayoutEntity {
    pub prefab: &'static str,
    /// Offset from the layout center in tile units. Prepared layouts include the orientation.
    pub offset: [f64; 2],
    pub properties: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreparedLayout {
    pub name: &'static str,
    /// Authored ground width. Procedural layouts can have no ground square.
    pub side: u32,
    radius: f64,
    #[serde(skip)]
    positioned: bool,
    /// ReserveSpace reads this square one column at a time. Zero preserves the existing tile.
    pub tiles: Vec<u16>,
    pub start_mask: u8,
    pub fill_mask: u8,
    pub layout_position: u8,
    pub entities: Vec<LayoutEntity>,
}

impl PreparedLayout {
    pub fn radius(&self) -> f64 {
        self.radius
    }

    /// Tile coordinates passed to the entity callback for this placement mode.
    pub fn tile_position(&self, origin: [i32; 2], entity: &LayoutEntity) -> [f64; 2] {
        let shift = if self.positioned { 0.5 } else { -0.5 };
        std::array::from_fn(|i| f64::from(origin[i]) + self.radius() + shift + entity.offset[i])
    }

    /// Paint a positioned layout, reserve its objects' tiles and emit their unjittered coordinates.
    pub(in crate::vanilla) fn install_positioned(
        &self,
        map: &mut SurfaceTerrain,
        origin: [i32; 2],
    ) -> Vec<GroundEntity> {
        let side = map.side as i32;
        let index = |x: i32, y: i32| {
            ((0..side).contains(&x) && (0..side).contains(&y))
                .then(|| y as usize * side as usize + x as usize)
        };
        for (col, column) in self
            .tiles
            .chunks_exact(self.side.max(1) as usize)
            .enumerate()
        {
            for (row, &tile) in column.iter().enumerate() {
                if tile != 0
                    && let Some(i) = index(origin[0] + col as i32 + 1, origin[1] + row as i32 + 1)
                {
                    map.tiles[i] = tile;
                    map.tiledata[i] |= 0x4000;
                }
            }
        }
        self.entities
            .iter()
            .map(|item| {
                let position = self.tile_position(origin, item);
                if let Some(i) = index(position[0] as i32, position[1] as i32) {
                    map.tiledata[i] |= 0x4000;
                }
                let world = position.map(|v| (v - f64::from(side) / 2.0) * 4.0);
                GroundEntity::from_layout(item, world)
            })
            .collect()
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Direction {
    North,
    East,
    South,
    West,
}

impl Direction {
    fn transform(self) -> (bool, bool, bool) {
        match self {
            Self::North => (false, true, false),
            Self::East => (true, false, false),
            Self::South => (false, false, true),
            Self::West => (true, true, true),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct LayoutSpec<'a> {
    pub side: u32,
    pub ground: &'a [u16],
    pub scale: f64,
    pub start_mask: u8,
    pub fill_mask: u8,
    pub layout_position: u8,
    pub disable_transform: bool,
    pub force_rotation: Option<Direction>,
}

impl Default for LayoutSpec<'_> {
    fn default() -> Self {
        Self {
            side: 0,
            ground: &[],
            scale: 1.0,
            start_mask: 0,
            fill_mask: 0,
            layout_position: 0,
            disable_transform: false,
            force_rotation: None,
        }
    }
}

fn prepare_objects(
    name: &'static str,
    spec: LayoutSpec<'_>,
    entities: Vec<LayoutEntity>,
    rng: &mut WorldRng,
) -> Result<PreparedLayout> {
    orient(name, spec, entities, rng, false)
}

fn orient(
    name: &'static str,
    spec: LayoutSpec<'_>,
    mut entities: Vec<LayoutEntity>,
    rng: &mut WorldRng,
    positioned: bool,
) -> Result<PreparedLayout> {
    let random = if spec.disable_transform {
        (false, true, false)
    } else {
        (rng.index(2)? == 0, rng.index(2)? == 1, rng.index(2)? == 1)
    };
    // A forced rotation overrides the result after consuming the three random choices.
    let (swap, mut flip_x, mut flip_y) = spec.force_rotation.map_or(random, Direction::transform);
    if positioned {
        flip_x = !flip_x;
        flip_y = !flip_y;
    }
    let side = spec.side as usize;
    let mut tiles = Vec::with_capacity(side * side);
    for x in 0..side {
        for y in 0..side {
            let (mut column, mut row) = if swap { (y, x) } else { (x, y) };
            if flip_x {
                column = side - 1 - column;
            }
            if flip_y {
                row = side - 1 - row;
            }
            tiles.push(spec.ground[row * side + column]);
        }
    }
    let radius = if side == 0 {
        let mut min = [1_000_000.0_f64; 2];
        let mut max = [-1_000_000.0_f64; 2];
        for entity in &entities {
            for i in 0..2 {
                min[i] = min[i].min(entity.offset[i]);
                max[i] = max[i].max(entity.offset[i]);
            }
        }
        spec.scale * ((max[0] - min[0]) / 2.0).max((max[1] - min[1]) / 2.0)
    } else {
        f64::from(spec.side) / 2.0
    };
    let transform = |[x, y]: [f64; 2]| {
        let mut offset = [if flip_x { -x } else { x }, if flip_y { -y } else { y }];
        if swap {
            offset.swap(0, 1);
        }
        offset
    };
    for entity in &mut entities {
        entity.offset = transform(entity.offset).map(|v| v * spec.scale);
        if let Some(rotation) = entity
            .properties
            .get_mut("data")
            .and_then(|v| v.get_mut("savedrotation"))
            .and_then(Value::as_object_mut)
        {
            let angle = rotation
                .get("rotation")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                / (180.0 / std::f64::consts::PI);
            let [x, z] = transform([angle.cos(), -angle.sin()]);
            let degrees = ((-z).atan2(x) / (std::f64::consts::PI / 180.0) + 0.5).floor();
            rotation.insert("rotation".into(), (degrees as i32).into());
        }
    }
    Ok(PreparedLayout {
        name,
        side: spec.side,
        radius,
        positioned,
        tiles,
        start_mask: spec.start_mask,
        fill_mask: spec.fill_mask,
        layout_position: spec.layout_position,
        entities,
    })
}

//! Ocean terrain conversion on the default surface of dedicated build 763928.
mod blend;
mod population;
pub(in crate::vanilla) use population::populate;
pub use population::{OceanPopulation, WaterPopulation};
mod pieces;
mod surface;
pub use pieces::OceanLayout;
pub(in crate::vanilla) use pieces::{OceanLayouts, place_water_layouts};
pub use surface::{OceanSurface, surface_ocean};
pub(in crate::vanilla) use surface::{from_rooms, with_ocean};
mod docks;
pub(in crate::vanilla) use docks::generate_monkey_docks;
#[cfg(test)]
mod tests;

use anyhow::{Result, ensure};

use super::{
    geometry::raster::{NoiseAxis, sample_perlin},
    map::land,
};

const IMPASSABLE: u16 = 1;
pub(super) const COASTAL: u16 = 201;
const SHORE: u16 = 202;
pub(super) const SWELL: u16 = 203;
pub(super) const ROUGH: u16 = 204;
const BRINE: u16 = 205;
const HAZARDOUS: u16 = 207;
const WATERLOG: u16 = 208;

pub(super) fn ocean(tile: u16) -> bool {
    matches!(tile, 201..=247 | 10_498..=14_594)
}

fn impassable(tile: u16) -> bool {
    matches!(tile, IMPASSABLE | 128..=200 | 14_595..=18_691)
}

/// Paint ocean tiles in the row-major map produced after the ocean set pieces are placed.
/// `random` supplies the world's next Lua random draw in [0, 1] at this stage.
/// The conversion consumes six offsets and one draw per inclusive boundary coordinate.
pub fn convert_impassable_to_water(
    [width, height]: [u32; 2],
    tiles: &mut [u16],
    mut random: impl FnMut() -> f64,
) -> Result<()> {
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) == tiles.len() as u64,
        "ocean dimensions must match the tile grid"
    );
    let mut grid = Grid {
        width: width.into(),
        height: height.into(),
        tiles,
    };
    grid.square_fill();
    grid.ground_fill();
    grid.noise(&mut random);
    blend::smooth(&mut grid);
    grid.add_shore();
    grid.void_outline(&mut random);
    Ok(())
}

struct Grid<'a> {
    width: i64,
    height: i64,
    tiles: &'a mut [u16],
}

impl Grid<'_> {
    fn index(&self, x: i64, y: i64) -> Option<usize> {
        (x >= 0 && x < self.width && y >= 0 && y < self.height)
            .then(|| (y * self.width + x) as usize)
    }

    fn get(&self, x: i64, y: i64) -> u16 {
        self.index(x, y).map_or(u16::MAX, |i| self.tiles[i])
    }

    fn set(&mut self, x: i64, y: i64, tile: u16) {
        if let Some(i) = self.index(x, y) {
            self.tiles[i] = tile;
        }
    }

    // Padding represents off-map neighbors, which cannot start or propagate a fill.
    fn padded_mask(&self, pad: usize, matches: impl Fn(u16) -> bool) -> Vec<u8> {
        let width = self.width as usize;
        let stride = width + 2 * pad;
        let mut mask = vec![0; stride * (self.height as usize + 2 * pad)];
        for (tiles, row) in self
            .tiles
            .chunks_exact(width)
            .zip(mask.chunks_exact_mut(stride).skip(pad))
        {
            for (&tile, flag) in tiles.iter().zip(&mut row[pad..]) {
                *flag = u8::from(matches(tile));
            }
        }
        mask
    }

    fn square_fill(&mut self) {
        const RADIUS: usize = 4;
        const SPAN: usize = 2 * RADIUS + 1;
        let (width, height) = (self.width as usize, self.height as usize);
        let stride = width + 2 * RADIUS;
        let mut wet = self.padded_mask(RADIUS, |tile| impassable(tile) || ocean(tile));
        for y in 0..height {
            let mut painted_until = 0;
            for x in 0..width {
                if !land(self.tiles[y * width + x]) {
                    continue;
                }
                let top = y * stride + x;
                let bottom = top + (SPAN - 1) * stride;
                if !wet[top..top + SPAN].contains(&1)
                    && !wet[bottom..bottom + SPAN].contains(&1)
                    && !(1..SPAN - 1).any(|dy| {
                        let left = top + dy * stride;
                        wet[left] | wet[left + SPAN - 1] != 0
                    })
                {
                    continue;
                }
                // Squares in the same row overlap. Each column only needs painting once.
                let start = x.saturating_sub(RADIUS).max(painted_until);
                let end = (x + RADIUS + 1).min(width);
                for yy in y.saturating_sub(RADIUS)..(y + RADIUS + 1).min(height) {
                    for xx in start..end {
                        let tile = &mut self.tiles[yy * width + xx];
                        if !land(*tile) {
                            *tile = COASTAL;
                            // Unclassified tiles can now trigger a later square.
                            wet[(yy + RADIUS) * stride + xx + RADIUS] = 1;
                        }
                    }
                }
                painted_until = end;
            }
        }
    }

    fn ground_fill(&mut self) {
        const JUMP: usize = 8;
        let (width, height) = (self.width as usize, self.height as usize);
        let stride = width + 2 * JUMP;
        let dry = self.padded_mask(JUMP, land);
        let mut reached = dry.clone();
        let mut next = vec![0; dry.len()];
        // Water one tile from land starts a fill, followed by three cardinal jumps of eight.
        for step in [1, JUMP, JUMP, JUMP] {
            let vertical = step * stride;
            for y in 0..height {
                let start = (y + JUMP) * stride + JUMP;
                for i in start..start + width {
                    next[i] = (1 - dry[i])
                        & (reached[i]
                            | reached[i - step]
                            | reached[i + step]
                            | reached[i - vertical]
                            | reached[i + vertical]);
                }
            }
            std::mem::swap(&mut reached, &mut next);
        }
        for (row, flags) in self
            .tiles
            .chunks_exact_mut(width)
            .zip(reached.chunks_exact(stride).skip(JUMP))
        {
            for (tile, &flag) in row.iter_mut().zip(&flags[JUMP..]) {
                if flag != 0 {
                    *tile = COASTAL;
                }
            }
        }
    }

    fn noise(&mut self, random: &mut impl FnMut() -> f64) {
        let mut offset = |extent: i64| ((2 * extent + 1) as f64 * random()).floor() - extent as f64;
        let mut pair = || [offset(self.width), offset(self.height)];
        let water = pair();
        // The disabled coral branch still advances the stream.
        let _ = pair();
        let grave = pair();
        let water_x = axis_octaves::<6>(self.width, water[0], 3.0);
        let water_y = axis_octaves::<6>(self.height, water[1], 3.0);
        let grave_x = axis_octaves::<4>(self.width, grave[0], 18.0);
        let grave_y = axis_octaves::<4>(self.height, grave[1], 18.0);
        for (y, row) in self.tiles.chunks_exact_mut(self.width as usize).enumerate() {
            for (x, tile) in row.iter_mut().enumerate() {
                if *tile == IMPASSABLE {
                    *tile = if octave_noise(&water_x[x], &water_y[y]) > 0.55 {
                        SWELL
                    } else if octave_noise(&grave_x[x], &grave_y[y]) > 0.65 {
                        HAZARDOUS
                    } else {
                        ROUGH
                    };
                }
            }
        }
    }

    fn add_shore(&mut self) {
        let width = self.width as usize;
        let stride = width + 2;
        // SHORE is still ocean, so a painted tile never becomes a new shore source.
        let seeds = self.padded_mask(1, |tile| {
            !ocean(tile) && !impassable(tile) && tile != u16::MAX
        });
        let mut nearby = vec![0; stride];
        for (y, row) in self.tiles.chunks_exact_mut(width).enumerate() {
            let top = y * stride;
            for (x, flag) in nearby.iter_mut().enumerate() {
                *flag = seeds[top + x] | seeds[top + stride + x] | seeds[top + 2 * stride + x];
            }
            for (tile, neighbors) in row.iter_mut().zip(nearby.windows(3)) {
                if neighbors[0] | neighbors[1] | neighbors[2] != 0 && ocean(*tile) && *tile != BRINE
                {
                    *tile = SHORE;
                }
            }
        }
    }

    fn void_outline(&mut self, random: &mut impl FnMut() -> f64) {
        const DEPTH: i64 = 14;
        for (vertical, reverse) in [(true, false), (true, true), (false, false), (false, true)] {
            let (extent, across) = if vertical {
                (self.height, self.width)
            } else {
                (self.width, self.height)
            };
            let (mut depth, mut previous) = (DEPTH, DEPTH);
            for i in 0..=extent {
                let corner = i <= DEPTH || i >= extent - 2 * DEPTH;
                let (max, deeper, shallower) = if corner {
                    (DEPTH, 0.75, 0.1)
                } else {
                    (9, 0.25, 0.25)
                };
                let draw = random();
                let mut next = if depth < max && draw <= deeper {
                    depth + 1
                } else if draw > 1.0 - shallower {
                    (depth - 1).max(1)
                } else {
                    depth
                };
                if next == previous && next != depth {
                    next = depth;
                }
                (previous, depth) = (depth, next);
                let point = |d| {
                    // The high edge starts one tile beyond the last writable coordinate.
                    let j = if reverse { across - d } else { d };
                    if vertical { (j, i) } else { (i, j) }
                };
                for d in 0..=depth {
                    let (x, y) = point(d);
                    self.set(x, y, IMPASSABLE);
                }
                for d in [depth + 1, depth + 2] {
                    let (x, y) = point(d);
                    if self.get(x, y) != IMPASSABLE {
                        self.set(x, y, ROUGH);
                    }
                }
            }
        }
    }
}

// Every tile in a column or row samples the same lattice coordinates at each octave.
fn axis_octaves<const N: usize>(side: i64, offset: f64, scale: f64) -> Vec<[NoiseAxis; N]> {
    (0..side)
        .map(|p| {
            let base = scale * (p as f64 / side as f64 - 0.5 + offset);
            std::array::from_fn(|i| NoiseAxis::new(((2_u32 << i) as f64) * base))
        })
        .collect()
}

fn octave_noise<const N: usize>(x: &[NoiseAxis; N], y: &[NoiseAxis; N]) -> f64 {
    let (mut noise, mut total, mut amp) = (0.0, 0.0, 1.0);
    for (&x, &y) in x.iter().zip(y) {
        noise += amp * sample_perlin(x, y);
        total += amp;
        amp *= 0.5;
    }
    noise / total
}

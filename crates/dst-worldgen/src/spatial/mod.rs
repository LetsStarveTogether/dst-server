//! World positions are continuous. Regions and fields sample the native tile centres.
mod distance;
mod region;
mod rooms;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use image::GrayImage;

use crate::{Layer, MapView};

pub use distance::{DistanceField, LocationScore};
pub use region::{Component, Region, Square};
pub use rooms::Room;

pub const TILE_SCALE: u32 = 4;
pub type Point = [f64; 2];
pub type Tile = [u32; 2];
pub type Link = [Point; 2];

// Both allocated ID ranges of each TileGroupManager group.
pub(crate) fn land(tile: u16) -> bool {
    matches!(tile, 2..=127 | 256..=10_497)
}

pub(crate) fn ocean(tile: u16) -> bool {
    matches!(tile, 201..=247 | 10_498..=14_594)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    width: u32,
    height: u32,
}

pub(crate) fn world_axis(tile: f64, size: u32) -> f64 {
    (tile - f64::from(size) / 2.) * f64::from(TILE_SCALE)
}

impl Grid {
    pub fn dimensions(self) -> Tile {
        [self.width, self.height]
    }

    pub fn world_to_tile(self, point: Point) -> Result<Tile> {
        Ok(self.coordinates(point)?.map(|v| v as u32))
    }

    // Continuous coordinates with integer tile boundaries, for tracing lines.
    fn coordinates(self, [x, z]: Point) -> Result<Point> {
        let axis = |v: f64, size: u32| {
            let tile = v / f64::from(TILE_SCALE) + (f64::from(size) + 1.) / 2.;
            ensure!(
                (0.0..f64::from(size)).contains(&tile),
                "world position outside the map"
            );
            Ok(tile)
        };
        Ok([axis(x, self.width)?, axis(z, self.height)?])
    }

    pub fn tile_to_world(self, [x, y]: Tile) -> Result<Point> {
        ensure!(x < self.width && y < self.height, "tile outside the map");
        Ok(self.center([x, y]))
    }

    fn center(self, [x, y]: Tile) -> Point {
        [
            world_axis(x.into(), self.width),
            world_axis(y.into(), self.height),
        ]
    }

    fn index(self, point: Point) -> Result<usize> {
        let [x, y] = self.world_to_tile(point)?;
        Ok((y * self.width + x) as usize)
    }

    fn tile(self, i: usize) -> Tile {
        [i as u32 % self.width, i as u32 / self.width]
    }

    fn neighbors(self, i: usize) -> impl Iterator<Item = usize> {
        let [x, y] = self.tile(i);
        let w = self.width as usize;
        [
            (x > 0).then(|| i - 1),
            (x + 1 < self.width).then_some(i + 1),
            (y > 0).then(|| i - w),
            (y + 1 < self.height).then_some(i + w),
        ]
        .into_iter()
        .flatten()
    }

    fn check(self, other: Self) -> Result<()> {
        ensure!(self == other, "map grid dimensions differ");
        Ok(())
    }
}

impl MapView {
    pub fn grid_shape(&self) -> Result<Grid> {
        self.validate_terrain()?;
        ensure!(
            self.tiles.len() < u32::MAX as usize,
            "grid too large for spatial queries"
        );
        Ok(Grid {
            width: self.width,
            height: self.height,
        })
    }

    pub fn tile_at(&self, point: Point) -> Result<u16> {
        Ok(self.tiles[self.grid_shape()?.index(point)?])
    }

    fn select_tiles(&self, mut matches: impl FnMut(u16) -> bool) -> Result<Region> {
        let grid = self.grid_shape()?;
        Ok(Region::from_iter(
            grid,
            self.tiles.iter().map(|&t| matches(t)),
        ))
    }

    pub fn land(&self) -> Result<Region> {
        self.select_tiles(land)
    }

    pub fn ocean(&self) -> Result<Region> {
        self.select_tiles(ocean)
    }

    /// Match saved tile names, including custom terrain with reassigned IDs.
    pub fn terrain(&self, names: &[&str]) -> Result<Region> {
        let mut selected = vec![
            false;
            self.tile_names
                .last_key_value()
                .map_or(0, |(id, _)| *id as usize + 1)
        ];
        for &name in names {
            let mut known = false;
            for (&id, tile) in &self.tile_names {
                if tile == name {
                    selected[id as usize] = true;
                    known = true;
                }
            }
            ensure!(known, "unknown terrain {name:?}");
        }
        self.select_tiles(|id| selected.get(id as usize).copied().unwrap_or(false))
    }

    /// Count exact instances, including multiple resources on the same tile.
    pub fn count_in(&self, prefab: &str, region: &Region) -> Result<usize> {
        self.grid_shape()?.check(region.grid)?;
        let mut count = 0;
        for entity in self.entities(prefab)? {
            count += usize::from(region.contains(entity.position())?);
        }
        Ok(count)
    }

    pub fn points(&self, points: &[Point]) -> Result<Region> {
        let grid = self.grid_shape()?;
        let mut mask = GrayImage::new(self.width, self.height);
        for &point in points {
            mask.as_mut()[grid.index(point)?] = 1;
        }
        Ok(Region { grid, mask })
    }

    /// The polylines used in previews. Road width and speed are not encoded here.
    pub fn road_region(&self) -> Result<Region> {
        let grid = self.grid_shape()?;
        let Layer::Present(roads) = &self.roads else {
            anyhow::bail!("roads unavailable in this map view")
        };
        let mut mask = GrayImage::new(self.width, self.height);
        for road in roads.values() {
            let mut last = None;
            for &point in &road.points {
                let next = grid
                    .coordinates(point)
                    .context("road control point")?
                    .map(|v| v as f32);
                // At exact corners the native brush steps along x first. Trace east
                // so reversing a saved segment preserves its cells and both endpoints.
                let prev = last.unwrap_or(next);
                let (a, b) = if prev[0] <= next[0] {
                    (prev, next)
                } else {
                    (next, prev)
                };
                trace_line(a, b, |x, y| {
                    if let Some(pixel) = mask.get_pixel_mut_checked(x as u32, y as u32) {
                        pixel[0] = 1;
                    }
                });
                last = Some(next);
            }
        }
        Ok(Region { grid, mask })
    }
}

/// Walk the tile boundaries crossed by a segment, including both endpoint cells.
pub(crate) fn trace_line(start: [f32; 2], end: [f32; 2], mut visit: impl FnMut(i32, i32)) {
    let [mut x, mut y] = start.map(|v| v.floor() as i32);
    let [end_x, end_y] = end.map(|v| v.floor() as i32);
    let [dx, dy] = [end[0] - start[0], end[1] - start[1]];
    let next_boundary = |v: f32, delta: f32| {
        if delta > 0. {
            v.floor() + 1. - v
        } else if delta < 0. {
            v - v.floor()
        } else {
            f32::INFINITY
        }
    };
    let mut error = next_boundary(start[0], dx) * dy.abs() - next_boundary(start[1], dy) * dx.abs();
    let step_x = if dx > 0. { 1 } else { -1 };
    let step_y = if dy > 0. { 1 } else { -1 };
    for _ in 0..=x.abs_diff(end_x) + y.abs_diff(end_y) {
        visit(x, y);
        // Rounding at a corner must not step past the last cell on either axis.
        if x == end_x || (y != end_y && error > 0.) {
            error -= dx.abs();
            y += step_y;
        } else {
            error += dy.abs();
            x += step_x;
        }
    }
}

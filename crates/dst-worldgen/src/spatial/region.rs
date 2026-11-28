use anyhow::Result;
use image::{GrayImage, Luma};
use imageproc::region_labelling::{Connectivity, connected_components};
use serde::Serialize;

use super::{Grid, Point, Tile};

/// A set of tiles on one map grid. All connectivity is through shared edges.
#[derive(Debug, Clone, PartialEq)]
pub struct Region {
    pub(super) grid: Grid,
    pub(super) mask: GrayImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Component {
    pub area: usize,
    /// A tile centre inside this component, for use with Region::component.
    pub point: Point,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Square {
    /// Lower-left tile and side length in tiles.
    pub tile: Tile,
    pub side: u32,
}

impl Region {
    pub(super) fn from_iter(grid: Grid, cells: impl Iterator<Item = bool>) -> Self {
        let mask = GrayImage::from_raw(grid.width, grid.height, cells.map(u8::from).collect())
            .expect("one mask value per tile");
        Self { grid, mask }
    }

    pub fn area(&self) -> usize {
        self.mask.iter().map(|&v| usize::from(v)).sum()
    }

    pub fn contains(&self, point: Point) -> Result<bool> {
        Ok(self.mask.as_raw()[self.grid.index(point)?] != 0)
    }

    pub fn tiles(&self) -> impl Iterator<Item = Tile> + '_ {
        self.indices().map(|i| self.grid.tile(i))
    }

    pub(super) fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.mask
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| (v != 0).then_some(i))
    }

    fn combine(&self, other: &Self, op: impl Fn(u8, u8) -> bool) -> Result<Self> {
        self.grid.check(other.grid)?;
        Ok(Self::from_iter(
            self.grid,
            self.mask
                .iter()
                .zip(other.mask.iter())
                .map(|(&a, &b)| op(a, b)),
        ))
    }

    pub fn union(&self, other: &Self) -> Result<Self> {
        self.combine(other, |a, b| a | b != 0)
    }

    pub fn intersection(&self, other: &Self) -> Result<Self> {
        self.combine(other, |a, b| a & b != 0)
    }

    pub fn difference(&self, other: &Self) -> Result<Self> {
        self.combine(other, |a, b| a > b)
    }

    pub fn boundary(&self) -> Self {
        let mut mask = GrayImage::new(self.grid.width, self.grid.height);
        for i in self.indices() {
            if self
                .grid
                .neighbors(i)
                .filter(|&j| self.mask.as_raw()[j] != 0)
                .count()
                < 4
            {
                mask.as_mut()[i] = 1;
            }
        }
        Self {
            grid: self.grid,
            mask,
        }
    }

    fn labels(&self) -> Vec<u32> {
        // imageproc reserves label zero and indexes its table from one.
        if let &[pixel] = self.mask.as_raw().as_slice() {
            return vec![u32::from(pixel)];
        }
        connected_components(&self.mask, Connectivity::Four, Luma([0])).into_raw()
    }

    /// Summarise components without materialising a full mask for each island.
    pub fn components(&self) -> Vec<Component> {
        let labels = self.labels();
        let mut groups = Vec::new();
        for i in self.indices() {
            let label = labels[i] as usize;
            if label > groups.len() {
                groups.push(Component {
                    area: 0,
                    point: self.grid.center(self.grid.tile(i)),
                });
            }
            groups[label - 1].area += 1;
        }
        groups
    }

    /// A starting point outside the selection has an empty component.
    pub fn component(&self, point: Point) -> Result<Self> {
        let index = self.grid.index(point)?;
        let labels = self.labels();
        let id = labels[index];
        Ok(Self::from_iter(
            self.grid,
            labels.iter().map(|&v| id != 0 && v == id),
        ))
    }

    /// Largest axis-aligned square of selected tiles. Ties follow row-major order.
    pub fn largest_square(&self) -> Option<Square> {
        let width = self.grid.width as usize;
        let mut row = vec![0u32; width + 1];
        let mut best = None;
        for (y, cells) in self.mask.chunks_exact(width).enumerate() {
            let mut diagonal = 0;
            for (x, &selected) in cells.iter().enumerate() {
                let above = row[x + 1];
                let side = if selected == 0 {
                    0
                } else {
                    1 + row[x].min(above).min(diagonal)
                };
                diagonal = above;
                row[x + 1] = side;
                if side > best.map_or(0, |s: Square| s.side) {
                    best = Some(Square {
                        tile: [x as u32 + 1 - side, y as u32 + 1 - side],
                        side,
                    });
                }
            }
        }
        best
    }
}

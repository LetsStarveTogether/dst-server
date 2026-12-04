//! Local terrain shared by the cave's labyrinth and tiled mazes.

use anyhow::{Context, Result, ensure};

use super::{SiteCell, points::shuffle_native, raster::SiteTiles};
#[cfg(test)]
use super::{SitePosition, raster::visit_site_tiles};
use crate::vanilla::WorldRng;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::vanilla) struct MazePoint {
    pub x: i32,
    pub y: i32,
    pub kind: i32,
}

pub(in crate::vanilla) struct MazeRegion {
    pub(in crate::vanilla) origin: [f32; 2],
    pub(in crate::vanilla) size: [usize; 2],
    pub(in crate::vanilla) mask: Vec<bool>,
    /// Global and local tile indices for the final write back into the cave.
    writes: Vec<(usize, usize)>,
}

impl MazeRegion {
    #[cfg(test)]
    pub(in crate::vanilla) fn from_rooms(
        side: u32,
        sites: &[SitePosition<'_>],
        cells: &[SiteCell<'_>],
        rooms: &[usize],
    ) -> Option<Self> {
        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        for &room in rooms {
            for p in &cells[room].polygon {
                for axis in 0..2 {
                    min[axis] = min[axis].min(p[axis]);
                    max[axis] = max[axis].max(p[axis]);
                }
            }
        }
        let size = std::array::from_fn(|axis| (max[axis] - min[axis]) as usize);
        if size.contains(&0) {
            return None;
        }
        let mut mask = vec![false; size[0] * size[1]];
        let mut writes = Vec::new();
        let width = side as usize;
        for &room in rooms {
            let position = [sites[room].x as f32, sites[room].y as f32];
            visit_site_tiles(side, position, &cells[room].polygon, |index| {
                let [x, y] = [(index % width) as f32, (index / width) as f32];
                if x >= max[0].floor() - 1.0 || y >= max[1].floor() - 1.0 {
                    return;
                }
                let [lx, ly] = [x - min[0], y - min[1]];
                let local = ly as usize * size[0] + lx as usize;
                mask[local] = true;
                if lx >= 0.0 && ly >= 0.0 {
                    writes.push((index, local));
                }
            });
        }
        Some(Self {
            origin: min,
            size,
            mask,
            writes,
        })
    }

    pub(in crate::vanilla) fn from_cached_rooms(
        cells: &[SiteCell<'_>],
        site_tiles: &SiteTiles,
        rooms: &[usize],
    ) -> Option<Self> {
        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        for &room in rooms {
            for p in &cells[room].polygon {
                for axis in 0..2 {
                    min[axis] = min[axis].min(p[axis]);
                    max[axis] = max[axis].max(p[axis]);
                }
            }
        }
        let size = std::array::from_fn(|axis| (max[axis] - min[axis]) as usize);
        if size.contains(&0) {
            return None;
        }
        let mut mask = vec![false; size[0] * size[1]];
        let mut writes = Vec::new();
        let max_x_lim = max[0].floor() - 1.0;
        let max_y_lim = max[1].floor() - 1.0;
        for &room in rooms {
            for &tile in site_tiles.get(room) {
                let [x, y] = [f32::from(tile.x), f32::from(tile.y)];
                if x >= max_x_lim || y >= max_y_lim {
                    continue;
                }
                let [lx, ly] = [x - min[0], y - min[1]];
                let local = ly as usize * size[0] + lx as usize;
                mask[local] = true;
                if lx >= 0.0 && ly >= 0.0 {
                    writes.push((tile.index as usize, local));
                }
            }
        }
        Some(Self {
            origin: min,
            size,
            mask,
            writes,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cell {
    Wall,
    Unseen,
    Frontier,
    Passage,
}

const STEPS: [[i32; 2]; 4] = [[-1, 0], [1, 0], [0, -1], [0, 1]];

struct Labyrinth {
    width: usize,
    height: usize,
    cells: Vec<Cell>,
}

/// RunMaze(GROWINGTREE_4WAY) operates on complete 2 × 2 blocks of the room mask.
pub(in crate::vanilla) fn run_labyrinth(
    region: &MazeRegion,
    tiles: &mut [u16],
    bias: i32,
    rng: &mut WorldRng,
) -> Result<Vec<MazePoint>> {
    let [w, h] = region.size;
    let (width, height) = (w / 2, h / 2);
    let mut cells = Vec::with_capacity(width * height);
    let mut starts = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let i = (y * w + x) * 2;
            let state = if !region.mask[i] {
                // Outside the mask already counts as a passage when inspecting a border.
                Cell::Passage
            } else if region.mask[i + 1] && region.mask[i + w] && region.mask[i + w + 1] {
                starts.push([x as i32, y as i32]);
                Cell::Unseen
            } else {
                Cell::Wall
            };
            cells.push(state);
        }
    }
    shuffle_native(&mut starts, || rng.next_word());
    let mut grid = Labyrinth {
        width,
        height,
        cells,
    };
    let mut frontier = Vec::new();
    let start = starts
        .first()
        .context("labyrinth has no complete 2 × 2 cell")?;
    grid.carve(*start, &mut frontier, rng);
    ensure!(!frontier.is_empty(), "labyrinth starts in an isolated cell");
    let exponent = std::f64::consts::E.powf(-f64::from(bias)) as f32;
    while !frontier.is_empty() {
        let unit = rng.next_word() as f32 * (1.0 / 4_294_967_296.0);
        let index = (unit.powf(exponent) * (frontier.len() - 1) as f32) as usize;
        let pos = frontier.remove(index);
        if grid.can_carve(pos) {
            grid.carve(pos, &mut frontier, rng);
        } else {
            grid.cells[pos[1] as usize * width + pos[0] as usize] = Cell::Wall;
        }
    }
    for &(global, local) in &region.writes {
        let [x, y] = [(local % w) / 2, (local / w) / 2];
        if x < width && y < height {
            tiles[global] = if grid.cells[y * width + x] == Cell::Passage {
                18
            } else {
                1
            };
        }
    }
    Ok(grid.dead_ends(region.origin))
}

impl Labyrinth {
    fn index(&self, [x, y]: [i32; 2]) -> Option<usize> {
        let (x, y) = (x as usize, y as usize);
        (x < self.width && y < self.height).then(|| y * self.width + x)
    }

    fn passage(&self, pos: [i32; 2]) -> bool {
        self.index(pos)
            .is_some_and(|i| self.cells[i] == Cell::Passage)
    }

    fn exits(&self, [x, y]: [i32; 2]) -> impl Iterator<Item = [i32; 2]> {
        STEPS
            .into_iter()
            .filter(move |[dx, dy]| self.passage([x + dx, y + dy]))
    }

    fn carve(&mut self, [x, y]: [i32; 2], frontier: &mut Vec<[i32; 2]>, rng: &mut WorldRng) {
        self.cells[y as usize * self.width + x as usize] = Cell::Passage;
        let start = frontier.len();
        for [dx, dy] in STEPS {
            let next = [x + dx, y + dy];
            if let Some(i) = self.index(next)
                && self.cells[i] == Cell::Unseen
            {
                self.cells[i] = Cell::Frontier;
                frontier.push(next);
            }
        }
        shuffle_native(&mut frontier[start..], || rng.next_word());
    }

    fn can_carve(&self, [x, y]: [i32; 2]) -> bool {
        let mut exits = self.exits([x, y]);
        let Some([dx, dy]) = exits.next() else {
            return false;
        };
        // A one-cell corridor must also keep its far two diagonal corners apart.
        exits.next().is_none()
            && !self.passage([x - dx + dy, y - dy + dx])
            && !self.passage([x - dx - dy, y - dy - dx])
    }

    fn dead_ends(&self, origin: [f32; 2]) -> Vec<MazePoint> {
        let mut ends = Vec::new();
        for y in (0..self.height as i32).rev() {
            for x in 0..self.width as i32 {
                if !self.passage([x, y]) {
                    continue;
                }
                let mut exits = self.exits([x, y]);
                if let Some([dx, dy]) = exits.next()
                    && exits.next().is_none()
                    && self.exits([x + dx, y + dy]).count() == 2
                {
                    ends.push(MazePoint {
                        x: (origin[0] + (2 * x) as f32) as i32,
                        y: (origin[1] + (2 * y) as f32) as i32,
                        kind: 0,
                    });
                }
            }
        }
        ends
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::vanilla::{
        cave_story,
        geometry::site_cells,
        tests::{hex, tile_digest},
    };

    #[test]
    fn native_labyrinth_passages_chests_and_rng() -> Result<()> {
        // Each entrance offset and exit were observed on the original 763928 cave.
        for (seed, entrance, patch, chests, tiles, next) in [
            (
                12346,
                189_644,
                [56, 285],
                "eb30605c265ff4f9b9a5929df3de109bf46b52387a74f155810d73eeb87410a8",
                "3ef0164318bfef5d77eb83487745d246e6039f83d1112de33d2393dc4bc73ccd",
                552_142_732,
            ),
            (
                318735,
                156_751,
                [35, 160],
                "8f742d8b12cb7b7b31a6d336e48e9c3b8a9350547c1b4bb5501c6c0cfa5aa6c3",
                "59630bfb7d15266ddb65e6ae878f8b79a07f17f89ab72cdaa71225dda2b94979",
                615_468_122,
            ),
        ] {
            check(seed, entrance, patch, chests, tiles, next)?;
        }
        Ok(())
    }

    fn check(
        seed: u32,
        entrance: usize,
        [x, y]: [usize; 2],
        chest_digest: &str,
        patch_digest: &str,
        next: u32,
    ) -> Result<()> {
        let story = cave_story(seed)?;
        let frame = story.terrain_frame()?;
        let cells = site_cells(frame.side, &frame.sites)?;
        let rooms: Vec<_> = cells
            .iter()
            .enumerate()
            .filter_map(|(i, cell)| cell.id.ends_with(":Labyrinth").then_some(i))
            .collect();
        let region = MazeRegion::from_rooms(frame.side, &frame.sites, &cells, &rooms).unwrap();
        let mut rng = WorldRng::seeded(seed);
        for _ in 1..entrance {
            rng.next_word();
        }
        let bias = (rng.unit() * 10.0 - 2.5).floor() as i32;
        let width = frame.side as usize;
        let mut tiles = vec![u16::MAX; width * width];
        let chests = run_labyrinth(&region, &mut tiles, bias, &mut rng)?;
        let mut chest_hash = Sha256::new();
        for point in chests {
            for value in [point.x, point.y, point.kind] {
                chest_hash.update(value.to_le_bytes());
            }
        }
        assert_eq!(
            hex(&chest_hash.finalize()),
            chest_digest,
            "chests for {seed}"
        );
        let patch: Vec<_> = (y..y + 16)
            .flat_map(|row| tiles[row * width + x..row * width + x + 16].iter().copied())
            .collect();
        assert_eq!(tile_digest(&patch), patch_digest, "passages for {seed}");
        assert_eq!(rng.next_word(), next, "continuation for {seed}");
        Ok(())
    }
}

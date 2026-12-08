//! Ground cleanup between ConvertGround and PopulateVoronoi on build 763928.

use anyhow::{Result, ensure};
use serde::Serialize;

use super::map::land;

#[cfg(test)]
pub(in crate::vanilla) mod tests;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize)]
pub struct GroundCleanup {
    pub singles_replaced: usize,
    /// Absent when the world's keep_disconnected_tiles setting skips the check.
    pub disconnected_replaced: Option<usize>,
    pub retry: bool,
}

/// Run the cleanup on the layout-adjusted, row-major terrain and packed tile data.
/// The standard survival forest keeps disconnected tiles and passes `None`.
/// To check them, supply the tile containing the native START site (floor both coordinates).
/// Protected indices come from MakeSafeFromDisconnect. A continued attempt clears them.
/// The game discards a rejected attempt before ClearSafeFromDisconnect would run.
pub fn clean_ground(
    [width, height]: [u32; 2],
    tiles: &mut [u16],
    tiledata: &mut [u16],
    protected: &mut Vec<usize>,
    check_from: Option<[u32; 2]>,
) -> Result<GroundCleanup> {
    ensure!(
        width > 0
            && height > 0
            && u64::from(width) * u64::from(height) == tiles.len() as u64
            && tiles.len() == tiledata.len(),
        "ground dimensions must match terrain and packed tile data"
    );
    if let Some([x, y]) = check_from {
        ensure!(x < width && y < height, "START tile is outside the map");
    }
    let (width, height) = (width as usize, height as usize);
    let singles_replaced = replace_singles(width, height, tiles);
    let disconnected_replaced = check_from.map(|[x, y]| {
        let start = y as usize * width + x as usize;
        remove_disconnected(width, height, tiles, tiledata, protected, start)
    });
    let retry = disconnected_replaced.is_some_and(|n| n > tiles.len() / 20);
    if !retry {
        protected.clear();
    }
    Ok(GroundCleanup {
        singles_replaced,
        disconnected_replaced,
        retry,
    })
}

pub(in crate::vanilla) fn replace_singles(width: usize, height: usize, tiles: &mut [u16]) -> usize {
    let mut count = 0;
    for y in 1..height.saturating_sub(1) {
        let row = y * width;
        let mut left = tiles[row];
        let mut left_land = land(left);
        for x in 1..width.saturating_sub(1) {
            let i = row + x;
            let current = tiles[i];
            let current_land = land(current);
            if current_land != left_land
                && land(tiles[i + 1]) == left_land
                && land(tiles[i - width]) == left_land
                && land(tiles[i + width]) == left_land
            {
                tiles[i] = left;
                count += 1;
            } else {
                left = current;
                left_land = current_land;
            }
        }
    }
    count
}

fn walkable(tile: u16) -> bool {
    land(tile) || tile == 200 // FAKE_GROUND joins rooms while the world is generated.
}

fn remove_disconnected(
    width: usize,
    height: usize,
    tiles: &mut [u16],
    tiledata: &mut [u16],
    protected: &[usize],
    start: usize,
) -> usize {
    // A blocked frame lets every cell use the same eight neighbour offsets.
    let stride = width + 2;
    let mut pending = vec![false; stride * (height + 2)];
    let rows = pending.chunks_exact_mut(stride).skip(1);
    for (row, mask) in tiles.chunks_exact(width).zip(rows) {
        for (&tile, cell) in row.iter().zip(&mut mask[1..=width]) {
            *cell = walkable(tile);
        }
    }
    let padded = |i: usize| (i / width + 1) * stride + (i % width + 1);
    // START seeds its eight neighbours. It becomes reachable when a neighbour leads back.
    let mut open = vec![padded(start)];
    while let Some(i) = open.pop() {
        let up = i - stride;
        let down = i + stride;
        for j in [up - 1, up, up + 1, i - 1, i + 1, down - 1, down, down + 1] {
            if pending[j] {
                pending[j] = false;
                open.push(j);
            }
        }
    }
    // A protected cell survives on its own. Its neighbours receive no protection.
    for &i in protected {
        if i < tiles.len() {
            pending[padded(i)] = false;
        }
    }
    let mut count = 0;
    let rows = pending.chunks_exact(stride).skip(1).take(height);
    for (i, &unvisited) in rows.flat_map(|row| &row[1..=width]).enumerate() {
        if unvisited {
            tiles[i] = 1;
            tiledata[i] |= 0x2000;
            count += 1;
        }
    }
    count
}

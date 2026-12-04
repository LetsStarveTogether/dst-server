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
    let mut reached = vec![false; tiles.len()];
    // START seeds its eight neighbours. It becomes reachable when a neighbour leads back.
    let mut open = Vec::with_capacity(tiles.len() / 2);
    open.push((start % width, start / width, start));
    let last_x = width - 1;
    let last_y = height - 1;
    while let Some((x, y, i)) = open.pop() {
        if x > 0 && x < last_x && y > 0 && y < last_y {
            let up = i - width;
            let down = i + width;
            for (nx, ny, j) in [
                (x - 1, y - 1, up - 1),
                (x, y - 1, up),
                (x + 1, y - 1, up + 1),
                (x - 1, y, i - 1),
                (x + 1, y, i + 1),
                (x - 1, y + 1, down - 1),
                (x, y + 1, down),
                (x + 1, y + 1, down + 1),
            ] {
                if !reached[j] && walkable(tiles[j]) {
                    reached[j] = true;
                    open.push((nx, ny, j));
                }
            }
        } else {
            for yy in y.saturating_sub(1)..=(y + 1).min(last_y) {
                let row = yy * width;
                for xx in x.saturating_sub(1)..=(x + 1).min(last_x) {
                    let j = row + xx;
                    if j != i && !reached[j] && walkable(tiles[j]) {
                        reached[j] = true;
                        open.push((xx, yy, j));
                    }
                }
            }
        }
    }
    // A protected cell survives on its own. Its neighbours receive no protection.
    for &i in protected {
        if let Some(cell) = reached.get_mut(i) {
            *cell = true;
        }
    }
    let mut count = 0;
    for (i, tile) in tiles.iter_mut().enumerate() {
        if !reached[i] && walkable(*tile) {
            *tile = 1;
            tiledata[i] |= 0x2000;
            count += 1;
        }
    }
    count
}

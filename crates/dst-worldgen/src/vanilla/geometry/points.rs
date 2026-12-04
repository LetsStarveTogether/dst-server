use anyhow::{Result, ensure};
use serde::Serialize;

use super::raster::{SiteTile, visit_site_tiles};

#[derive(Debug, PartialEq, Eq, Clone, Copy, Serialize)]
pub struct SitePoint {
    pub x: u32,
    pub y: u32,
    pub tile: u16,
}

/// Reproduce GetPointsForSite with the current terrain, packed tiledata and world RNG.
/// Entries reserved by layouts already placed are hidden. The original surface
/// uses ROAD (2) as the returned terrain type for barren ground.
pub fn points_for_site(
    side: u32,
    position: [f32; 2],
    polygon: &[[f32; 2]],
    tiles: &[u16],
    tiledata: &[u16],
    next_word: impl FnMut() -> u32,
) -> Result<Vec<SitePoint>> {
    let width = side as usize;
    ensure!(
        side > 0 && width.checked_mul(width) == Some(tiles.len()) && tiles.len() == tiledata.len(),
        "terrain and tiledata must each contain {side} × {side} tiles"
    );
    let mut points = Vec::new();
    visit_site_tiles(side, position, polygon, |i| points.push(i));
    shuffle_native(&mut points, next_word);
    Ok(points
        .into_iter()
        .filter_map(|i| {
            let flags = tiledata[i];
            if flags & 0x4000 != 0 || invalid_tile(tiles[i]) {
                return None;
            }
            Some(SitePoint {
                x: (i % width) as u32,
                y: (i / width) as u32,
                tile: if flags & 0x2000 != 0 { 2 } else { tiles[i] },
            })
        })
        .collect())
}

/// Cached variant of `points_for_site` operating directly on precomputed `(index, x, y)` tiles.
pub(in crate::vanilla) fn points_for_cached_site(
    site_tiles: &[SiteTile],
    tiles: &[u16],
    tiledata: &[u16],
    next_word: impl FnMut() -> u32,
) -> Vec<SitePoint> {
    let mut scratch = Vec::with_capacity(site_tiles.len());
    let mut out = Vec::with_capacity(site_tiles.len());
    points_for_cached_site_into(
        site_tiles,
        tiles,
        tiledata,
        next_word,
        &mut scratch,
        &mut out,
    );
    out
}

/// Reusable-buffer variant of `points_for_cached_site` for room loops.
pub(in crate::vanilla) fn points_for_cached_site_into(
    site_tiles: &[SiteTile],
    tiles: &[u16],
    tiledata: &[u16],
    next_word: impl FnMut() -> u32,
    scratch: &mut Vec<SiteTile>,
    out: &mut Vec<SitePoint>,
) {
    scratch.clear();
    scratch.extend_from_slice(site_tiles);
    shuffle_native(scratch, next_word);
    out.clear();
    out.extend(scratch.iter().filter_map(|&t| {
        let i = t.index as usize;
        let flags = tiledata[i];
        if flags & 0x4000 != 0 || invalid_tile(tiles[i]) {
            return None;
        }
        Some(SitePoint {
            x: u32::from(t.x),
            y: u32::from(t.y),
            tile: if flags & 0x2000 != 0 { 2 } else { tiles[i] },
        })
    }));
}

/// TileGroups.InvalidTiles includes the two impassable ranges and both named sentinels.
pub(in crate::vanilla) fn invalid_tile(tile: u16) -> bool {
    tile == u16::MAX || crate::vanilla::map::impassable(tile)
}

/// The native shuffle first draws a bounded signed 31-bit integer from the shared PCG.
pub(in crate::vanilla) fn shuffle_native<T>(items: &mut [T], mut next_word: impl FnMut() -> u32) {
    for i in 1..items.len() {
        let word = loop {
            let word = next_word();
            if word >= 2 {
                break word;
            }
        };
        let reduced = word % i32::MAX as u32;
        let j = match u32::try_from(i + 1) {
            Ok(bound) => (reduced % bound) as usize,
            Err(_) => reduced as usize % (i + 1),
        };
        items.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vanilla::WorldRng;
    use sha2::{Digest, Sha256};
    use std::fmt::Write;

    #[test]
    fn first_natural_marsh_query_preserves_the_native_draw_order() {
        // Build 763928, surface seed 12346. The marsh has 145 geometric candidates.
        // Prior layouts reserved this 4 × 4 block and three individual tiles.
        let side = 441;
        let tiles = vec![8; side * side];
        let mut flags = vec![0; tiles.len()];
        for y in 272..=275 {
            flags[y * side + 305..=y * side + 308].fill(0x4000);
        }
        for (x, y) in [(305, 279), (304, 280), (305, 280)] {
            flags[y * side + x] = 0x4000;
        }
        let position = [308.29364, 272.9339];
        let polygon = [
            [311.612_37, 267.005_6],
            [313.9, 277.3],
            [303.5, 280.5],
            [300.35715, 274.2143],
            [305.0, 264.0],
        ];
        // Both witnesses stopped at the first natural Lua call after static layouts.
        // A second private run reserved (303, 272) immediately before that call.
        for (reserve_first, expected) in [
            (
                false,
                "e7de377df9a664c08c71789b7be7769bee1279d6fd282e89e406198566f148e8",
            ),
            (
                true,
                "61d87a074663980d4fec4ce6d6e32ca6d9ed83e05c78c7a4decc1d7b4d491af1",
            ),
        ] {
            if reserve_first {
                flags[272 * side + 303] = 0x4000;
            }
            let mut rng = WorldRng::seeded(12346);
            for _ in 0..212_543 {
                rng.next_word();
            }
            let points = points_for_site(side as u32, position, &polygon, &tiles, &flags, || {
                rng.next_word()
            })
            .unwrap();
            let mut rows = String::new();
            for p in points {
                writeln!(rows, "{}\t{}\t{}", p.x, p.y, p.tile).unwrap();
            }
            let mut digest = String::new();
            for byte in Sha256::digest(rows) {
                write!(digest, "{byte:02x}").unwrap();
            }
            assert_eq!(digest, expected);
            assert_eq!(rng.next_word(), 0x6c43_4e2f);
        }
    }
}

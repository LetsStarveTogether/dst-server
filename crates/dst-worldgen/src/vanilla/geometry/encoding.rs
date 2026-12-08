//! Auxiliary layers written by the standard surface's final `GetEncodedMap(false)`.

use crate::vanilla::{map::land, ocean::ocean};

pub(in crate::vanilla) fn navigation(tiles: &[u16]) -> Vec<u16> {
    tiles
        .iter()
        .map(|&tile| {
            if land(tile) || ocean(tile) {
                0xffff
            } else {
                0x7fff
            }
        })
        .collect()
}

//! Terrain written by build 763928's ConvertToTileMap, before islands are separated.

use super::{SiteCell, frame::TerrainSite};
use crate::vanilla::WorldRng;

const IMPASSABLE: u16 = 1;

/// Packed tiledata before terrain edge flags are cleared by island separation and connectivity.
pub(in crate::vanilla) fn variations(side: u32, rng: &mut WorldRng) -> Vec<u16> {
    // Bits 8–11 select the tile variation. The edge painters clear bit 15 along their paths.
    (0..u64::from(side).pow(2))
        .map(|_| 0x90ff | ((rng.next_word() & 15) as u16) << 8)
        .collect()
}

pub(in crate::vanilla) fn rasterize(
    side: u32,
    sites: &[TerrainSite<'_>],
    cells: &[SiteCell<'_>],
) -> Vec<u16> {
    assert_eq!(sites.len(), cells.len());
    let width = side as usize;
    let mut tiles = vec![IMPASSABLE; width * width];
    for (site, cell) in sites.iter().zip(cells) {
        // Blank and Random nodes participate in Voronoi construction but do not paint terrain.
        if matches!(site.kind, 1 | 3) {
            continue;
        }
        let palette = noise_palette(site.tile);
        visit_site_tiles(side, site.position, &cell.polygon, |index| {
            tiles[index] = match palette {
                Some((bands, last)) => {
                    let n = perlin((index % width) as f64 / 8.0, (index / width) as f64 / 8.0);
                    bands
                        .iter()
                        .find(|(limit, _)| n < *limit)
                        .map_or(last, |&(_, t)| t)
                }
                None => site.tile,
            };
        });
    }
    tiles
}

/// The game enumerates columns, then rows; GetPointsForSite shuffles this sequence.
pub(in crate::vanilla) fn visit_site_tiles(
    side: u32,
    position: [f32; 2],
    polygon: &[[f32; 2]],
    mut visit: impl FnMut(usize),
) {
    if polygon.len() < 3 {
        return;
    }
    let width = side as usize;
    let bounds = |axis: usize| {
        let (min, max) = polygon
            .iter()
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), vertex| {
                (lo.min(vertex[axis]), hi.max(vertex[axis]))
            });
        let center = position[axis];
        (min.max(center - 20.0) as usize)..(max.min(center + 20.0).ceil() as usize).min(width)
    };
    let ys = bounds(1);
    let mut edges = Vec::with_capacity(polygon.len());
    let mut previous = polygon[polygon.len() - 1];
    for &end in polygon {
        let [sx, sy] = previous;
        let [ex, ey] = end;
        let first = ys.start.max(sy.min(ey).ceil() as usize);
        let last = ys.end.min(sy.max(ey).ceil() as usize);
        if first < last {
            edges.push((sx, sy, ex - sx, ey - sy, first, last));
        }
        previous = end;
    }
    let mut winding = vec![0i32; ys.len()];
    for x in bounds(0) {
        winding.fill(0);
        let px = x as f32;
        for &(sx, sy, dx, dy, first, last) in &edges {
            let cross_x = dy * (px - sx);
            let band = &mut winding[first - ys.start..last - ys.start];
            for (value, y) in band.iter_mut().zip(first..last) {
                let cross = dx * (y as f32 - sy) - cross_x;
                if dy > 0.0 && cross > 0.0 {
                    *value += 1;
                } else if dy < 0.0 && cross < 0.0 {
                    *value -= 1;
                }
            }
        }
        let dx = px - position[0];
        for (y, &count) in ys.clone().zip(&winding) {
            let dy = y as f32 - position[1];
            if count != 0 && (dx * dx + dy * dy).sqrt() < 20.0 {
                visit(y * width + x);
            }
        }
    }
}

type NoisePalette = (&'static [(f64, u16)], u16);

// Original IDs from tiledefs.lua; noisetilefunctions.lua supplies the upper thresholds and outputs.
fn noise_palette(tile: u16) -> Option<NoisePalette> {
    Some(match tile {
        120 => (
            &[
                (0.25, 14),
                (0.35, 46),
                (0.4, 14),
                (0.45, 46),
                (0.55, 14),
                (0.65, 46),
            ],
            14,
        ), // fungus moon
        121 => (&[(0.4, 3), (0.6, 43), (0.8, 3)], 43), // meteor mine
        122 => (&[(0.55, 42), (0.75, 43)], 42),        // meteor coast
        123 => (&[(0.4, 4)], 31),                      // desert dirt
        124 => (&[(0.75, 1), (0.85, 13)], 1),          // abyss
        126 => (&[(0.25, 1), (0.4, 13), (0.7, 16)], 1), // cave
        127 => (
            &[
                (0.25, 1),
                (0.35, 17),
                (0.4, 4),
                (0.45, 14),
                (0.55, 4),
                (0.65, 16),
            ],
            1,
        ), // fungus
        8449 => (&[(0.35, 13)], 260),                  // vent
        110..=119 | 125 | 8450..=10497 => (
            &[
                (0.25, 1),
                (0.26, 2),
                (0.35, 3),
                (0.4, 4),
                (0.5, 6),
                (0.75, 7),
            ],
            8,
        ), // ground
        _ => return None,
    })
}

#[derive(Clone, Copy)]
pub(in crate::vanilla) struct NoiseAxis {
    lattice: u8,
    corner_hashes: [u8; 2],
    fraction: f64,
    fade: f64,
}

impl NoiseAxis {
    pub(in crate::vanilla) fn new(value: f64) -> Self {
        let base = value.floor();
        let t = value - base;
        let lattice = base as i64 as u8;
        Self {
            lattice,
            corner_hashes: [
                PERMUTATION[lattice as usize],
                PERMUTATION[lattice.wrapping_add(1) as usize],
            ],
            fraction: t,
            fade: t * t * t * (t * (t * 6.0 - 15.0) + 10.0),
        }
    }
}

/// Ken Perlin's improved 3D noise sampled at z = 0. The game maps the result to [0, 1].
pub(in crate::vanilla) fn perlin(x: f64, y: f64) -> f64 {
    sample_perlin(NoiseAxis::new(x), NoiseAxis::new(y))
}

#[inline]
pub(in crate::vanilla) fn sample_perlin(x: NoiseAxis, y: NoiseAxis) -> f64 {
    let grad = |i: usize, j: u8| {
        let index = x.corner_hashes[i].wrapping_add(y.lattice).wrapping_add(j);
        let [dx, dy] = PLANAR_GRADIENTS[index as usize];
        dx * (x.fraction - i as f64) + dy * (y.fraction - f64::from(j))
    };
    let mix = |a: f64, b: f64, t: f64| a + t * (b - a);
    (1.0 + mix(
        mix(grad(0, 0), grad(1, 0), x.fade),
        mix(grad(0, 1), grad(1, 1), x.fade),
        y.fade,
    )) * 0.5
}

// For the z=0 slice, the last two permutation lookups and the gradient direction
// depend only on the x-corner hash plus the y-corner lattice coordinate.
const PLANAR_GRADIENTS: [[f64; 2]; 256] = {
    let mut table = [[0.0; 2]; 256];
    let mut i = 0;
    while i < table.len() {
        let h = PERMUTATION[PERMUTATION[i] as usize] & 15;
        let u = if h & 1 == 0 { 1.0 } else { -1.0 };
        let v = if h & 2 == 0 { 1.0 } else { -1.0 };
        table[i] = match h {
            0..4 => [u, v],
            4..8 => [u, 0.0],
            12 | 14 => [v, u],
            _ => [0.0, u],
        };
        i += 1;
    }
    table
};

// The fixed permutation in the Improved Noise reference (https://cs.nyu.edu/~perlin/noise/).
#[rustfmt::skip]
pub(in crate::vanilla) const PERMUTATION: [u8; 256] = [
    151, 160, 137,  91,  90,  15, 131,  13, 201,  95,  96,  53, 194, 233,   7, 225,
    140,  36, 103,  30,  69, 142,   8,  99,  37, 240,  21,  10,  23, 190,   6, 148,
    247, 120, 234,  75,   0,  26, 197,  62,  94, 252, 219, 203, 117,  35,  11,  32,
     57, 177,  33,  88, 237, 149,  56,  87, 174,  20, 125, 136, 171, 168,  68, 175,
     74, 165,  71, 134, 139,  48,  27, 166,  77, 146, 158, 231,  83, 111, 229, 122,
     60, 211, 133, 230, 220, 105,  92,  41,  55,  46, 245,  40, 244, 102, 143,  54,
     65,  25,  63, 161,   1, 216,  80,  73, 209,  76, 132, 187, 208,  89,  18, 169,
    200, 196, 135, 130, 116, 188, 159,  86, 164, 100, 109, 198, 173, 186,   3,  64,
     52, 217, 226, 250, 124, 123,   5, 202,  38, 147, 118, 126, 255,  82,  85, 212,
    207, 206,  59, 227,  47,  16,  58,  17, 182, 189,  28,  42, 223, 183, 170, 213,
    119, 248, 152,   2,  44, 154, 163,  70, 221, 153, 101, 155, 167,  43, 172,   9,
    129,  22,  39, 253,  19,  98, 108, 110,  79, 113, 224, 232, 178, 185, 112, 104,
    218, 246,  97, 228, 251,  34, 242, 193, 238, 210, 144,  12, 191, 179, 162, 241,
     81,  51, 145, 235, 249,  14, 239, 107,  49, 192, 214,  31, 181, 199, 106, 157,
    184,  84, 204, 176, 115, 121,  50,  45, 127,   4, 150, 254, 138, 236, 205,  93,
    222, 114,  67,  29,  24,  72, 243, 141, 128, 195,  78,  66, 215,  61, 156, 180,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocean_and_ground_use_the_native_perlin_field() {
        // Global perlin(x, y, 0) in the 763928 worldgen Lua VM, including coordinates used by ocean.
        for (x, y, expected) in [
            (0.25, 0.375, 0.4872398376464844_f64),
            (-0.125, 0.75, 0.32993651181459427),
            (3900.123456, -750.333333, 0.3061157368640355),
            (-166.00123, -1011.12345, 0.5613831551172033),
        ] {
            assert_eq!(perlin(x, y).to_bits(), expected.to_bits());
        }
    }
}

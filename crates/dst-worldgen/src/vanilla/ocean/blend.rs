use std::f32::consts::PI;

use super::{BRINE, COASTAL, Grid, HAZARDOUS, IMPASSABLE, ROUGH, SWELL, WATERLOG, ocean};

pub(super) fn smooth(grid: &mut Grid<'_>) {
    const RADIUS: usize = 7;
    // GenerateBlendedMap uses a truncated Gaussian and zero outside the map.
    let scale = 1.0 / (2.0 * PI * 9.0).sqrt();
    let kernel: [f32; 2 * RADIUS + 1] = std::array::from_fn(|i| {
        let d = i as f32 - RADIUS as f32;
        (-d * d / 18.0).exp() * scale
    });
    let width = grid.width as usize;
    let height = grid.height as usize;
    let mut horizontal = vec![[0.0; 3]; grid.tiles.len()];
    let mut source = vec![[0.0; 3]; width + 2 * RADIUS];
    for (tiles, row) in grid
        .tiles
        .chunks_exact(width)
        .zip(horizontal.chunks_exact_mut(width))
    {
        for (levels, &tile) in source[RADIUS..RADIUS + width].iter_mut().zip(tiles) {
            let elevation = match tile {
                COASTAL => 0.9,
                SWELL => 0.4,
                ROUGH | HAZARDOUS | IMPASSABLE => 0.0,
                _ => 1.0,
            };
            *levels = [
                elevation,
                f32::from(tile == HAZARDOUS),
                f32::from(tile == BRINE),
            ];
        }
        for (tap, &weight) in kernel.iter().enumerate() {
            add_row(row, &source[tap..tap + width], weight);
        }
    }
    let mut vertical = vec![[0.0; 3]; width];
    for (y, tiles) in grid.tiles.chunks_exact_mut(width).enumerate() {
        vertical.fill([0.0; 3]);
        let start = y.saturating_sub(RADIUS);
        let end = (y + RADIUS + 1).min(height);
        for (row, &weight) in horizontal[start * width..end * width]
            .chunks_exact(width)
            .zip(&kernel[start + RADIUS - y..])
        {
            add_row(&mut vertical, row, weight);
        }
        let edge_y = y.min(height - y);
        for (x, (tile, &levels)) in tiles.iter_mut().zip(&vertical).enumerate() {
            if !ocean(*tile) && *tile != IMPASSABLE {
                continue;
            }
            let [elevation, grave, coral] = levels.map(f64::from);
            let distance = x.min(width - x).min(edge_y);
            let falloff = distance.saturating_sub(15).min(4) as f64 / 4.0;
            *tile = if elevation > 0.45 {
                if *tile == WATERLOG {
                    WATERLOG
                } else if *tile == BRINE && coral * falloff > 0.2 {
                    BRINE
                } else {
                    COASTAL
                }
            } else if elevation > 0.05 {
                SWELL
            } else if grave * falloff > 0.3 {
                HAZARDOUS
            } else {
                ROUGH
            };
        }
    }
}

// Work across adjacent outputs. Each component still accumulates weights in native order.
fn add_row(out: &mut [[f32; 3]], samples: &[[f32; 3]], weight: f32) {
    for (value, &sample) in out
        .as_flattened_mut()
        .iter_mut()
        .zip(samples.as_flattened())
    {
        *value += sample * weight;
    }
}

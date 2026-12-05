use std::f32::consts::PI;

use super::{BRINE, COASTAL, Grid, HAZARDOUS, IMPASSABLE, ROUGH, SWELL, WATERLOG, ocean};

const RADIUS: usize = 7;
const TAPS: usize = 2 * RADIUS + 1;

pub(super) fn smooth(grid: &mut Grid<'_>) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available on this host.
        unsafe { smooth_avx2(grid) };
        return;
    }
    smooth_impl(grid);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn smooth_avx2(grid: &mut Grid<'_>) {
    smooth_impl(grid);
}

#[inline(always)]
fn smooth_impl(grid: &mut Grid<'_>) {
    // GenerateBlendedMap uses a truncated Gaussian and zero outside the map.
    let scale = 1.0 / (2.0 * PI * 9.0).sqrt();
    let kernel: [f32; TAPS] = std::array::from_fn(|i| {
        let d = i as f32 - RADIUS as f32;
        (-d * d / 18.0).exp() * scale
    });
    let width = grid.width as usize;
    let height = grid.height as usize;

    // Separate the three channels: elevation is dense across the map, while hazardous (grave)
    // and brine (coral) are sparse and only consulted under narrow branches.
    let mut elev_h = vec![0.0_f32; grid.tiles.len()];
    let mut grave_h: Vec<f32> = Vec::new();
    let mut grave_row_off = vec![usize::MAX; height];
    let mut coral_h: Vec<f32> = Vec::new();
    let mut coral_row_off = vec![usize::MAX; height];

    let mut elev_src = vec![0.0_f32; width + 2 * RADIUS];
    let mut grave_src = vec![0.0_f32; width + 2 * RADIUS];
    let mut coral_src = vec![0.0_f32; width + 2 * RADIUS];
    let mut row_has_special = vec![false; height];

    for (y, (tiles, elev_row)) in grid
        .tiles
        .chunks_exact(width)
        .zip(elev_h.chunks_exact_mut(width))
        .enumerate()
    {
        let mut has_grave = false;
        let mut has_coral = false;
        let mut has_waterlog = false;
        let elev_mid = &mut elev_src[RADIUS..RADIUS + width];
        for (dst, &tile) in elev_mid.iter_mut().zip(tiles) {
            let is_coastal = tile == COASTAL;
            let is_swell = tile == SWELL;
            let is_haz = tile == HAZARDOUS;
            let is_zero = (tile == ROUGH) | is_haz | (tile == IMPASSABLE);
            has_grave |= is_haz;
            has_coral |= tile == BRINE;
            has_waterlog |= tile == WATERLOG;
            *dst = if is_zero {
                0.0
            } else if is_coastal {
                0.9
            } else if is_swell {
                0.4
            } else {
                1.0
            };
        }
        row_has_special[y] = has_coral | has_waterlog;
        blur_row(elev_row, &elev_src, &kernel);

        if has_grave {
            for (dst, &tile) in grave_src[RADIUS..RADIUS + width].iter_mut().zip(tiles) {
                *dst = f32::from(tile == HAZARDOUS);
            }
            let off = grave_h.len();
            grave_h.resize(off + width, 0.0);
            blur_row(&mut grave_h[off..off + width], &grave_src, &kernel);
            grave_row_off[y] = off;
        }
        if has_coral {
            for (dst, &tile) in coral_src[RADIUS..RADIUS + width].iter_mut().zip(tiles) {
                *dst = f32::from(tile == BRINE);
            }
            let off = coral_h.len();
            coral_h.resize(off + width, 0.0);
            blur_row(&mut coral_h[off..off + width], &coral_src, &kernel);
            coral_row_off[y] = off;
        }
    }

    let mut elev_v = vec![0.0_f32; width];
    let mut grave_v = vec![0.0_f32; width];
    for (y, tiles) in grid.tiles.chunks_exact_mut(width).enumerate() {
        elev_v.fill(0.0);
        let start = y.saturating_sub(RADIUS);
        let end = (y + RADIUS + 1).min(height);
        let k_start = start + RADIUS - y;
        for (row, &weight) in elev_h[start * width..end * width]
            .chunks_exact(width)
            .zip(&kernel[k_start..])
        {
            add_row(&mut elev_v, row, weight);
        }
        let edge_y = y.min(height - y);
        let has_grave_window = edge_y > 15
            && grave_row_off[start..end]
                .iter()
                .any(|&off| off != usize::MAX);
        if has_grave_window {
            grave_v.fill(0.0);
            for (&off, &weight) in grave_row_off[start..end].iter().zip(&kernel[k_start..]) {
                if off != usize::MAX {
                    add_row(&mut grave_v, &grave_h[off..off + width], weight);
                }
            }
        }

        if !row_has_special[y] && (!has_grave_window || edge_y >= 19) {
            if !has_grave_window {
                for (tile, &elev) in tiles.iter_mut().zip(&elev_v) {
                    let t = *tile;
                    let is_target = ocean(t) | (t == IMPASSABLE);
                    let next = if elev > 0.45_f32 {
                        COASTAL
                    } else if elev >= 0.05_f32 {
                        SWELL
                    } else {
                        ROUGH
                    };
                    *tile = if is_target { next } else { t };
                }
            } else {
                let mid_lo = 19.min(width);
                let mid_hi = width.saturating_sub(18).max(mid_lo);
                for (x, (tile, (&elev, &gv))) in tiles[..mid_lo]
                    .iter_mut()
                    .zip(elev_v[..mid_lo].iter().zip(&grave_v[..mid_lo]))
                    .enumerate()
                {
                    if !ocean(*tile) && *tile != IMPASSABLE {
                        continue;
                    }
                    let falloff = x.min(width - x).saturating_sub(15).min(4) as f64 / 4.0;
                    *tile = if elev > 0.45_f32 {
                        COASTAL
                    } else if elev >= 0.05_f32 {
                        SWELL
                    } else if falloff > 0.0 && f64::from(gv) * falloff > 0.3 {
                        HAZARDOUS
                    } else {
                        ROUGH
                    };
                }
                for (tile, (&elev, &gv)) in tiles[mid_lo..mid_hi]
                    .iter_mut()
                    .zip(elev_v[mid_lo..mid_hi].iter().zip(&grave_v[mid_lo..mid_hi]))
                {
                    let t = *tile;
                    let is_target = ocean(t) | (t == IMPASSABLE);
                    let deep = if gv >= 0.3_f32 { HAZARDOUS } else { ROUGH };
                    let next = if elev > 0.45_f32 {
                        COASTAL
                    } else if elev >= 0.05_f32 {
                        SWELL
                    } else {
                        deep
                    };
                    *tile = if is_target { next } else { t };
                }
                for (off_x, (tile, (&elev, &gv))) in tiles[mid_hi..]
                    .iter_mut()
                    .zip(elev_v[mid_hi..].iter().zip(&grave_v[mid_hi..]))
                    .enumerate()
                {
                    if !ocean(*tile) && *tile != IMPASSABLE {
                        continue;
                    }
                    let x = mid_hi + off_x;
                    let falloff = x.min(width - x).saturating_sub(15).min(4) as f64 / 4.0;
                    *tile = if elev > 0.45_f32 {
                        COASTAL
                    } else if elev >= 0.05_f32 {
                        SWELL
                    } else if falloff > 0.0 && f64::from(gv) * falloff > 0.3 {
                        HAZARDOUS
                    } else {
                        ROUGH
                    };
                }
            }
        } else {
            for (x, (tile, &elev)) in tiles.iter_mut().zip(&elev_v).enumerate() {
                if !ocean(*tile) && *tile != IMPASSABLE {
                    continue;
                }
                let distance = x.min(width - x).min(edge_y);
                let falloff = distance.saturating_sub(15).min(4) as f64 / 4.0;
                *tile = if elev > 0.45_f32 {
                    if *tile == WATERLOG {
                        WATERLOG
                    } else if *tile == BRINE
                        && falloff > 0.0
                        && f64::from(vertical_at(
                            &coral_h,
                            &coral_row_off,
                            start,
                            end,
                            k_start,
                            x,
                            &kernel,
                        )) * falloff
                            > 0.2
                    {
                        BRINE
                    } else {
                        COASTAL
                    }
                } else if elev >= 0.05_f32 {
                    SWELL
                } else if has_grave_window && falloff > 0.0 && f64::from(grave_v[x]) * falloff > 0.3
                {
                    HAZARDOUS
                } else {
                    ROUGH
                };
            }
        }
    }
}

// Accumulate each horizontal tap in native 0..TAPS order, eight adjacent outputs at a time.
#[inline(always)]
fn blur_row(out: &mut [f32], source: &[f32], kernel: &[f32; TAPS]) {
    let (chunks, tail) = out.as_chunks_mut::<8>();
    for (c, dst) in chunks.iter_mut().enumerate() {
        let base = c * 8;
        let mut acc = [0.0_f32; 8];
        for (tap, &weight) in kernel.iter().enumerate() {
            let src: [f32; 8] = source[base + tap..base + tap + 8].try_into().unwrap();
            for k in 0..8 {
                acc[k] += src[k] * weight;
            }
        }
        *dst = acc;
    }
    let base = chunks.len() * 8;
    for (k, dst) in tail.iter_mut().enumerate() {
        let mut acc = 0.0_f32;
        for (tap, &weight) in kernel.iter().enumerate() {
            acc += source[base + k + tap] * weight;
        }
        *dst = acc;
    }
}

#[inline(always)]
fn add_row(out: &mut [f32], samples: &[f32], weight: f32) {
    let (out_c, out_t) = out.as_chunks_mut::<8>();
    let (in_c, in_t) = samples.as_chunks::<8>();
    for (dst, &src) in out_c.iter_mut().zip(in_c) {
        for k in 0..8 {
            dst[k] += src[k] * weight;
        }
    }
    for (dst, &src) in out_t.iter_mut().zip(in_t) {
        *dst += src * weight;
    }
}

// Sparse rows hold non-negative sums; skipping absent zero rows preserves exact f32 accumulation.
#[inline(always)]
fn vertical_at(
    buf: &[f32],
    row_off: &[usize],
    start: usize,
    end: usize,
    k_start: usize,
    x: usize,
    kernel: &[f32; TAPS],
) -> f32 {
    let mut sum = 0.0_f32;
    for (&off, &weight) in row_off[start..end].iter().zip(&kernel[k_start..]) {
        if off != usize::MAX {
            sum += buf[off + x] * weight;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    #[test]
    fn f32_blend_thresholds_match_f64_comparisons() {
        assert!(f64::from(0.45_f32) <= 0.45);
        assert!(f64::from(0.45_f32.next_up()) > 0.45);
        assert!(f64::from(0.05_f32) > 0.05);
        assert!(f64::from(0.05_f32.next_down()) <= 0.05);
        assert!(f64::from(0.3_f32) > 0.3);
        assert!(f64::from(0.3_f32.next_down()) <= 0.3);
    }
}

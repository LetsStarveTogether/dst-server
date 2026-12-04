//! Ocean terrain conversion on the default surface of dedicated build 763928.
mod blend;
mod population;
pub(in crate::vanilla) use population::populate;
pub use population::{OceanPopulation, WaterPopulation};
mod pieces;
mod surface;
pub use pieces::OceanLayout;
pub(in crate::vanilla) use pieces::{OceanLayouts, place_water_layouts};
pub use surface::{OceanSurface, surface_ocean};
pub(in crate::vanilla) use surface::{from_rooms, with_ocean};
mod docks;
pub(in crate::vanilla) use docks::generate_monkey_docks;
#[cfg(test)]
mod tests;

use anyhow::{Result, ensure};

use super::{
    geometry::raster::{NoiseAxis, PLANAR_GRADIENTS, sample_perlin},
    map::land,
};

const IMPASSABLE: u16 = 1;
pub(super) const COASTAL: u16 = 201;
const SHORE: u16 = 202;
pub(super) const SWELL: u16 = 203;
pub(super) const ROUGH: u16 = 204;
const BRINE: u16 = 205;
const HAZARDOUS: u16 = 207;
const WATERLOG: u16 = 208;

pub(super) fn ocean(tile: u16) -> bool {
    matches!(tile, 201..=247 | 10_498..=14_594)
}

fn impassable(tile: u16) -> bool {
    matches!(tile, IMPASSABLE | 128..=200 | 14_595..=18_691)
}

/// Paint ocean tiles in the row-major map produced after the ocean set pieces are placed.
/// `random` supplies the world's next Lua random draw in [0, 1] at this stage.
/// The conversion consumes six offsets and one draw per inclusive boundary coordinate.
pub fn convert_impassable_to_water(
    [width, height]: [u32; 2],
    tiles: &mut [u16],
    mut random: impl FnMut() -> f64,
) -> Result<()> {
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) == tiles.len() as u64,
        "ocean dimensions must match the tile grid"
    );
    let mut grid = Grid {
        width: width.into(),
        height: height.into(),
        tiles,
    };
    grid.square_fill();
    grid.ground_fill();
    grid.noise(&mut random);
    blend::smooth(&mut grid);
    grid.add_shore();
    grid.void_outline(&mut random);
    Ok(())
}

struct Grid<'a> {
    width: i64,
    height: i64,
    tiles: &'a mut [u16],
}

impl Grid<'_> {
    fn index(&self, x: i64, y: i64) -> Option<usize> {
        (x >= 0 && x < self.width && y >= 0 && y < self.height)
            .then(|| (y * self.width + x) as usize)
    }

    fn get(&self, x: i64, y: i64) -> u16 {
        self.index(x, y).map_or(u16::MAX, |i| self.tiles[i])
    }

    fn set(&mut self, x: i64, y: i64, tile: u16) {
        if let Some(i) = self.index(x, y) {
            self.tiles[i] = tile;
        }
    }

    // Padding represents off-map neighbors, which cannot start or propagate a fill.
    fn padded_mask(&self, pad: usize, matches: impl Fn(u16) -> bool) -> Vec<u8> {
        let width = self.width as usize;
        let stride = width + 2 * pad;
        let mut mask = vec![0; stride * (self.height as usize + 2 * pad)];
        for (tiles, row) in self
            .tiles
            .chunks_exact(width)
            .zip(mask.chunks_exact_mut(stride).skip(pad))
        {
            for (&tile, flag) in tiles.iter().zip(&mut row[pad..]) {
                *flag = u8::from(matches(tile));
            }
        }
        mask
    }

    fn square_fill(&mut self) {
        const RADIUS: usize = 4;
        const SPAN: usize = 2 * RADIUS + 1;
        let (width, height) = (self.width as usize, self.height as usize);
        let stride = width + 2 * RADIUS;
        let mut wet = self.padded_mask(RADIUS, |tile| impassable(tile) || ocean(tile));
        // Tracks the highest painted row+1 per column; since y increases monotonically,
        // overlapping squares from later rows only need to paint the newly exposed suffix.
        let mut col_painted_until = vec![0_usize; width];
        for y in 0..height {
            let mut painted_until = 0;
            let row_tiles = y * width;
            let row_wet = y * stride;
            let y_lo = y.saturating_sub(RADIUS);
            let y_hi = (y + RADIUS + 1).min(height);
            for x in 0..width {
                if !land(self.tiles[row_tiles + x]) {
                    continue;
                }
                let top = row_wet + x;
                let bottom = top + (SPAN - 1) * stride;
                let top8 = u64::from_ne_bytes(wet[top..top + 8].try_into().unwrap());
                let bot8 = u64::from_ne_bytes(wet[bottom..bottom + 8].try_into().unwrap());
                if (top8 | bot8) == 0 {
                    let mut border = wet[top + 8] | wet[bottom + 8];
                    let mut left = top + stride;
                    for _ in 1..SPAN - 1 {
                        border |= wet[left] | wet[left + SPAN - 1];
                        left += stride;
                    }
                    if border == 0 {
                        continue;
                    }
                }
                // Squares in the same row overlap. Each column only needs painting once.
                let start = x.saturating_sub(RADIUS).max(painted_until);
                let end = (x + RADIUS + 1).min(width);
                for (xx, col_done) in col_painted_until[start..end].iter_mut().enumerate() {
                    let xx = start + xx;
                    let yy_start = y_lo.max(*col_done);
                    for yy in yy_start..y_hi {
                        let tile = &mut self.tiles[yy * width + xx];
                        if !land(*tile) {
                            *tile = COASTAL;
                            // Unclassified tiles can now trigger a later square.
                            wet[(yy + RADIUS) * stride + xx + RADIUS] = 1;
                        }
                    }
                    *col_done = (*col_done).max(y_hi);
                }
                painted_until = end;
            }
        }
    }

    fn ground_fill(&mut self) {
        const JUMP: usize = 8;
        let (width, height) = (self.width as usize, self.height as usize);
        let stride = width + 2 * JUMP;
        let dry = self.padded_mask(JUMP, land);
        let mut reached = dry.clone();
        let mut next = vec![0; dry.len()];
        // Water one tile from land starts a fill, followed by three cardinal jumps of eight.
        for step in [1, JUMP, JUMP, JUMP] {
            let vertical = step * stride;
            for y in 0..height {
                let start = (y + JUMP) * stride + JUMP;
                for i in start..start + width {
                    next[i] = (1 - dry[i])
                        & (reached[i]
                            | reached[i - step]
                            | reached[i + step]
                            | reached[i - vertical]
                            | reached[i + vertical]);
                }
            }
            std::mem::swap(&mut reached, &mut next);
        }
        for (row, flags) in self
            .tiles
            .chunks_exact_mut(width)
            .zip(reached.chunks_exact(stride).skip(JUMP))
        {
            for (tile, &flag) in row.iter_mut().zip(&flags[JUMP..]) {
                if flag != 0 {
                    *tile = COASTAL;
                }
            }
        }
    }

    fn noise(&mut self, random: &mut impl FnMut() -> f64) {
        let mut offset = |extent: i64| ((2 * extent + 1) as f64 * random()).floor() - extent as f64;
        let mut pair = || [offset(self.width), offset(self.height)];
        let water = pair();
        // The disabled coral branch still advances the stream.
        let _ = pair();
        let grave = pair();
        let water_x = axis_octaves::<6>(self.width, water[0], 3.0);
        let water_y = axis_octaves::<6>(self.height, water[1], 3.0);
        let grave_x = axis_octaves::<4>(self.width, grave[0], 18.0);
        let grave_y = axis_octaves::<4>(self.height, grave[1], 18.0);
        let water_oct0 = OctaveRowAxis::from_octaves(&water_x, 0);
        let water_oct1 = OctaveRowAxis::from_octaves(&water_x, 1);
        let grave_oct0 = OctaveRowAxis::from_octaves(&grave_x, 0);

        let width = self.width as usize;
        let mut w0 = vec![0.0_f64; width];
        let mut w1 = vec![0.0_f64; width];
        let mut g0 = vec![0.0_f64; width];
        let mut water_gray = Vec::with_capacity(width);
        let mut grave_todo = Vec::with_capacity(width);

        const WATER_TOTAL: f64 = 1.96875; // 2.0 - 0.5^5
        const WATER_THRESH: f64 = 0.55;
        const WATER_HI: f64 = WATER_THRESH * WATER_TOTAL + 1e-11;
        const WATER_LO: f64 = WATER_THRESH * WATER_TOTAL - 1e-11;
        const WATER_REM0_HALF: f64 = 0.5 * (WATER_TOTAL - 1.0);
        const WATER_REM1: f64 = WATER_TOTAL - 1.5;
        const WATER_REM1_HALF: f64 = 0.5 * WATER_REM1;

        const GRAVE_TOTAL: f64 = 1.875; // 2.0 - 0.5^3
        const GRAVE_THRESH: f64 = 0.65;
        const GRAVE_HI: f64 = GRAVE_THRESH * GRAVE_TOTAL + 1e-11;
        const GRAVE_LO: f64 = GRAVE_THRESH * GRAVE_TOTAL - 1e-11;
        const GRAVE_REM0: f64 = GRAVE_TOTAL - 1.0;
        const GRAVE_REM0_HALF: f64 = 0.5 * GRAVE_REM0;

        for (y, row) in self.tiles.chunks_exact_mut(width).enumerate() {
            if !row.contains(&IMPASSABLE) {
                continue;
            }
            let wy = &water_y[y];
            let gy = &grave_y[y];

            eval_octave_row(&water_oct0, wy.axes[0], &mut w0);
            water_gray.clear();
            grave_todo.clear();
            let wy_rem0 = wy.rem_span[0];
            for (x, ((tile, &w0_val), &x_rem0)) in row
                .iter_mut()
                .zip(&w0)
                .zip(&water_oct0.rem_span)
                .enumerate()
            {
                if *tile != IMPASSABLE {
                    continue;
                }
                let mid = w0_val + WATER_REM0_HALF;
                let hw = x_rem0 + wy_rem0;
                if mid - hw > WATER_HI {
                    *tile = SWELL;
                } else if mid + hw < WATER_LO {
                    grave_todo.push(x);
                } else {
                    water_gray.push(x);
                }
            }

            if water_gray.len() >= 24 {
                eval_octave_row(&water_oct1, wy.axes[1], &mut w1);
                let wy_rem1 = wy.rem_span[1];
                for &x in &water_gray {
                    let n1 = w0[x] + 0.5 * w1[x];
                    let mid = n1 + WATER_REM1_HALF;
                    let hw = water_oct1.rem_span[x] + wy_rem1;
                    if mid - hw > WATER_HI {
                        row[x] = SWELL;
                    } else if mid + hw < WATER_LO {
                        grave_todo.push(x);
                    } else if exceeds_octave_noise_from(
                        &water_x[x],
                        wy,
                        WATER_THRESH,
                        2,
                        n1,
                        WATER_REM1,
                        0.25,
                    ) {
                        row[x] = SWELL;
                    } else {
                        grave_todo.push(x);
                    }
                }
            } else {
                for &x in &water_gray {
                    if exceeds_octave_noise_from(
                        &water_x[x],
                        wy,
                        WATER_THRESH,
                        1,
                        w0[x],
                        WATER_TOTAL - 1.0,
                        0.5,
                    ) {
                        row[x] = SWELL;
                    } else {
                        grave_todo.push(x);
                    }
                }
            }

            if grave_todo.len() >= 24 {
                eval_octave_row(&grave_oct0, gy.axes[0], &mut g0);
                let gy_rem0 = gy.rem_span[0];
                for &x in &grave_todo {
                    let n0 = g0[x];
                    let mid = n0 + GRAVE_REM0_HALF;
                    let hw = grave_oct0.rem_span[x] + gy_rem0;
                    row[x] = if mid - hw > GRAVE_HI {
                        HAZARDOUS
                    } else if mid + hw < GRAVE_LO {
                        ROUGH
                    } else if exceeds_octave_noise_from(
                        &grave_x[x],
                        gy,
                        GRAVE_THRESH,
                        1,
                        n0,
                        GRAVE_REM0,
                        0.5,
                    ) {
                        HAZARDOUS
                    } else {
                        ROUGH
                    };
                }
            } else {
                for &x in &grave_todo {
                    row[x] = if exceeds_octave_noise(&grave_x[x], gy, GRAVE_THRESH) {
                        HAZARDOUS
                    } else {
                        ROUGH
                    };
                }
            }
        }
    }

    fn add_shore(&mut self) {
        let width = self.width as usize;
        let stride = width + 2;
        // SHORE is still ocean, so a painted tile never becomes a new shore source.
        let seeds = self.padded_mask(1, |tile| {
            !ocean(tile) && !impassable(tile) && tile != u16::MAX
        });
        let mut nearby = vec![0; stride];
        for (y, row) in self.tiles.chunks_exact_mut(width).enumerate() {
            let top = y * stride;
            for (x, flag) in nearby.iter_mut().enumerate() {
                *flag = seeds[top + x] | seeds[top + stride + x] | seeds[top + 2 * stride + x];
            }
            for (tile, neighbors) in row.iter_mut().zip(nearby.windows(3)) {
                if neighbors[0] | neighbors[1] | neighbors[2] != 0 && ocean(*tile) && *tile != BRINE
                {
                    *tile = SHORE;
                }
            }
        }
    }

    fn void_outline(&mut self, random: &mut impl FnMut() -> f64) {
        const DEPTH: i64 = 14;
        for (vertical, reverse) in [(true, false), (true, true), (false, false), (false, true)] {
            let (extent, across) = if vertical {
                (self.height, self.width)
            } else {
                (self.width, self.height)
            };
            let (mut depth, mut previous) = (DEPTH, DEPTH);
            for i in 0..=extent {
                let corner = i <= DEPTH || i >= extent - 2 * DEPTH;
                let (max, deeper, shallower) = if corner {
                    (DEPTH, 0.75, 0.1)
                } else {
                    (9, 0.25, 0.25)
                };
                let draw = random();
                let mut next = if depth < max && draw <= deeper {
                    depth + 1
                } else if draw > 1.0 - shallower {
                    (depth - 1).max(1)
                } else {
                    depth
                };
                if next == previous && next != depth {
                    next = depth;
                }
                (previous, depth) = (depth, next);
                let point = |d| {
                    // The high edge starts one tile beyond the last writable coordinate.
                    let j = if reverse { across - d } else { d };
                    if vertical { (j, i) } else { (i, j) }
                };
                for d in 0..=depth {
                    let (x, y) = point(d);
                    self.set(x, y, IMPASSABLE);
                }
                for d in [depth + 1, depth + 2] {
                    let (x, y) = point(d);
                    if self.get(x, y) != IMPASSABLE {
                        self.set(x, y, ROUGH);
                    }
                }
            }
        }
    }
}

// Every tile in a column or row samples the same lattice coordinates at each octave.
// `rem_span[i]` stores sum_{k=i+1..N} 2^-k * axes[k].span for tight exact early-exit bounds.
struct AxisOctaves<const N: usize> {
    axes: [NoiseAxis; N],
    rem_span: [f64; N],
}

fn axis_octaves<const N: usize>(side: i64, offset: f64, scale: f64) -> Vec<AxisOctaves<N>> {
    (0..side)
        .map(|p| {
            let base = scale * (p as f64 / side as f64 - 0.5 + offset);
            let axes: [NoiseAxis; N] =
                std::array::from_fn(|i| NoiseAxis::new(((2_u32 << i) as f64) * base));
            let mut rem_span = [0.0; N];
            let mut acc = 0.0;
            for i in (0..N).rev() {
                rem_span[i] = acc;
                acc += 0.5_f64.powi(i as i32) * axes[i].span;
            }
            AxisOctaves { axes, rem_span }
        })
        .collect()
}

// SoA representation of a single octave along the x-axis, grouped into runs sharing the same
// lattice cell so gradients are loaded once per run and the inner loop vectorizes cleanly.
struct OctaveRowAxis {
    fraction: Vec<f64>,
    fraction_m1: Vec<f64>,
    fade: Vec<f64>,
    rem_span: Vec<f64>,
    runs: Vec<(usize, usize, u8, u8)>,
}

impl OctaveRowAxis {
    fn from_octaves<const N: usize>(xs: &[AxisOctaves<N>], octave: usize) -> Self {
        let len = xs.len();
        let mut fraction = Vec::with_capacity(len);
        let mut fraction_m1 = Vec::with_capacity(len);
        let mut fade = Vec::with_capacity(len);
        let mut rem_span = Vec::with_capacity(len);
        let mut runs: Vec<(usize, usize, u8, u8)> = Vec::new();
        for (x, item) in xs.iter().enumerate() {
            let ax = item.axes[octave];
            fraction.push(ax.fraction);
            fraction_m1.push(ax.fraction_m1);
            fade.push(ax.fade);
            rem_span.push(item.rem_span[octave]);
            let [c0, c1] = ax.corner_hashes;
            if let Some(last) = runs.last_mut()
                && last.2 == c0
                && last.3 == c1
            {
                last.1 = x + 1;
            } else {
                runs.push((x, x + 1, c0, c1));
            }
        }
        Self {
            fraction,
            fraction_m1,
            fade,
            rem_span,
            runs,
        }
    }
}

fn eval_octave_row(oct: &OctaveRowAxis, y: NoiseAxis, out: &mut [f64]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx512f") {
            // SAFETY: AVX-512F is available on this host.
            unsafe { eval_octave_row_avx512(oct, y, out) };
            return;
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 is available on this host.
            unsafe { eval_octave_row_avx2(oct, y, out) };
            return;
        }
    }
    eval_octave_row_impl(oct, y, out);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn eval_octave_row_avx512(oct: &OctaveRowAxis, y: NoiseAxis, out: &mut [f64]) {
    eval_octave_row_impl(oct, y, out);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn eval_octave_row_avx2(oct: &OctaveRowAxis, y: NoiseAxis, out: &mut [f64]) {
    eval_octave_row_impl(oct, y, out);
}

#[inline(always)]
fn eval_octave_row_impl(oct: &OctaveRowAxis, y: NoiseAxis, out: &mut [f64]) {
    let yf = y.fraction;
    let yfm1 = y.fraction_m1;
    let yfade = y.fade;
    for &(start, end, c0, c1) in &oct.runs {
        let [dx00, dy00] = PLANAR_GRADIENTS[c0.wrapping_add(y.lattice) as usize];
        let [dx10, dy10] = PLANAR_GRADIENTS[c1.wrapping_add(y.lattice) as usize];
        let [dx01, dy01] = PLANAR_GRADIENTS[c0.wrapping_add(y.lattice_p1) as usize];
        let [dx11, dy11] = PLANAR_GRADIENTS[c1.wrapping_add(y.lattice_p1) as usize];
        let cy00 = dy00 * yf;
        let cy10 = dy10 * yf;
        let cy01 = dy01 * yfm1;
        let cy11 = dy11 * yfm1;
        let frac = &oct.fraction[start..end];
        let frac_m1 = &oct.fraction_m1[start..end];
        let fade = &oct.fade[start..end];
        let dst = &mut out[start..end];
        for (((&f, &fm1), &fd), slot) in frac.iter().zip(frac_m1).zip(fade).zip(dst) {
            let g00 = dx00 * f + cy00;
            let g10 = dx10 * fm1 + cy10;
            let g01 = dx01 * f + cy01;
            let g11 = dx11 * fm1 + cy11;
            let lo = g00 + fd * (g10 - g00);
            let hi = g01 + fd * (g11 - g01);
            *slot = (1.0 + (lo + yfade * (hi - lo))) * 0.5;
        }
    }
}

// For every (x, y), sample_perlin(x, y) lies in [0.5 - (x.span + y.span), 0.5 + (x.span + y.span)].
// Using precomputed suffix spans per axis narrows remaining octave bounds by ~2x, letting most tiles
// decide after 1-2 octaves while keeping a 1e-11 margin for exact floating-point rounding.
#[inline(always)]
fn exceeds_octave_noise<const N: usize>(
    x: &AxisOctaves<N>,
    y: &AxisOctaves<N>,
    threshold: f64,
) -> bool {
    let total = 2.0 - 0.5_f64.powi((N - 1) as i32);
    exceeds_octave_noise_from(x, y, threshold, 0, 0.0, total, 1.0)
}

#[inline(always)]
fn exceeds_octave_noise_from<const N: usize>(
    x: &AxisOctaves<N>,
    y: &AxisOctaves<N>,
    threshold: f64,
    start: usize,
    mut noise: f64,
    mut rem: f64,
    mut amp: f64,
) -> bool {
    let total = 2.0 - 0.5_f64.powi((N - 1) as i32);
    let target = threshold * total;
    let hi_cut = target + 1e-11;
    let lo_cut = target - 1e-11;
    for i in start..N {
        noise += amp * sample_perlin(x.axes[i], y.axes[i]);
        rem -= amp;
        amp *= 0.5;
        if i + 1 < N {
            let mid = noise + 0.5 * rem;
            let hw = x.rem_span[i] + y.rem_span[i];
            if mid - hw > hi_cut {
                return true;
            }
            if mid + hw < lo_cut {
                return false;
            }
        }
    }
    noise / total > threshold
}

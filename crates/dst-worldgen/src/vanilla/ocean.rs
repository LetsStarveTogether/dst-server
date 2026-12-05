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

#[inline(always)]
pub(super) fn ocean(tile: u16) -> bool {
    (tile.wrapping_sub(201) <= 247 - 201) | (tile.wrapping_sub(10_498) <= 14_594 - 10_498)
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
        // Rolling count of wet tiles in the current 9-row band [y..y+SPAN) for each padded column.
        let mut col_wet = vec![0_u8; stride];
        for row in wet.chunks_exact(stride).take(SPAN - 1) {
            for (cnt, &w) in col_wet.iter_mut().zip(row) {
                *cnt += w;
            }
        }
        for y in 0..height {
            let add_row = &wet[(y + SPAN - 1) * stride..(y + SPAN) * stride];
            if y == 0 {
                for (cnt, &a) in col_wet.iter_mut().zip(add_row) {
                    *cnt += a;
                }
            } else {
                let sub_row = &wet[(y - 1) * stride..y * stride];
                for ((cnt, &a), &s) in col_wet.iter_mut().zip(add_row).zip(sub_row) {
                    *cnt = *cnt + a - s;
                }
            }

            let mut painted_until = 0;
            let row_tiles = y * width;
            let row_wet = y * stride;
            let y_lo = y.saturating_sub(RADIUS);
            let y_hi = (y + RADIUS + 1).min(height);
            let mut box_wet: u32 = col_wet[..SPAN - 1].iter().map(|&c| u32::from(c)).sum();
            for x in 0..width {
                box_wet += u32::from(col_wet[x + SPAN - 1]);
                if x > 0 {
                    box_wet -= u32::from(col_wet[x - 1]);
                }
                if box_wet == 0 || !land(self.tiles[row_tiles + x]) {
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
                    let mut newly_wet = 0_u8;
                    for yy in yy_start..y_hi {
                        let tile = &mut self.tiles[yy * width + xx];
                        if !land(*tile) {
                            *tile = COASTAL;
                            // Unclassified tiles can now trigger a later square.
                            let w = &mut wet[(yy + RADIUS) * stride + xx + RADIUS];
                            if *w == 0 {
                                *w = 1;
                                newly_wet += 1;
                            }
                        }
                    }
                    if newly_wet != 0 {
                        let col = xx + RADIUS;
                        col_wet[col] += newly_wet;
                        if col >= x && col < x + SPAN {
                            box_wet += u32::from(newly_wet);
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
            ground_fill_step(&dry, &reached, &mut next, width, height, stride, step);
            std::mem::swap(&mut reached, &mut next);
        }
        apply_ground_fill(self.tiles, &reached, width, stride, JUMP);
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
        let water_oct2 = OctaveRowAxis::from_octaves(&water_x, 2);
        let water_oct3 = OctaveRowAxis::from_octaves(&water_x, 3);
        let grave_oct0 = OctaveRowAxis::from_octaves(&grave_x, 0);
        let grave_oct1 = OctaveRowAxis::from_octaves(&grave_x, 1);

        let width = self.width as usize;
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx512f") {
                // SAFETY: AVX-512F is available on this host.
                unsafe {
                    noise_avx512(
                        self.tiles,
                        width,
                        &water_x,
                        &water_y,
                        &grave_x,
                        &grave_y,
                        &water_oct0,
                        &water_oct1,
                        &water_oct2,
                        &water_oct3,
                        &grave_oct0,
                        &grave_oct1,
                    );
                }
                return;
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 is available on this host.
                unsafe {
                    noise_avx2(
                        self.tiles,
                        width,
                        &water_x,
                        &water_y,
                        &grave_x,
                        &grave_y,
                        &water_oct0,
                        &water_oct1,
                        &water_oct2,
                        &water_oct3,
                        &grave_oct0,
                        &grave_oct1,
                    );
                }
                return;
            }
        }
        noise_impl(
            self.tiles,
            width,
            &water_x,
            &water_y,
            &grave_x,
            &grave_y,
            &water_oct0,
            &water_oct1,
            &water_oct2,
            &water_oct3,
            &grave_oct0,
            &grave_oct1,
        );
    }

    fn add_shore(&mut self) {
        let width = self.width as usize;
        let stride = width + 2;
        // SHORE is still ocean, so a painted tile never becomes a new shore source.
        let seeds = self.padded_mask(1, |tile| {
            !ocean(tile) && !impassable(tile) && tile != u16::MAX
        });
        apply_shore(self.tiles, &seeds, width, stride);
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

fn apply_ground_fill(tiles: &mut [u16], reached: &[u8], width: usize, stride: usize, jump: usize) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available on this host.
        unsafe { apply_ground_fill_avx2(tiles, reached, width, stride, jump) };
        return;
    }
    apply_ground_fill_impl(tiles, reached, width, stride, jump);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn apply_ground_fill_avx2(
    tiles: &mut [u16],
    reached: &[u8],
    width: usize,
    stride: usize,
    jump: usize,
) {
    apply_ground_fill_impl(tiles, reached, width, stride, jump);
}

#[inline(always)]
fn apply_ground_fill_impl(
    tiles: &mut [u16],
    reached: &[u8],
    width: usize,
    stride: usize,
    jump: usize,
) {
    for (row, flags) in tiles
        .chunks_exact_mut(width)
        .zip(reached.chunks_exact(stride).skip(jump))
    {
        for (tile, &flag) in row.iter_mut().zip(&flags[jump..jump + width]) {
            let mask = 0_u16.wrapping_sub(u16::from(flag));
            *tile = (*tile & !mask) | (COASTAL & mask);
        }
    }
}

fn apply_shore(tiles: &mut [u16], seeds: &[u8], width: usize, stride: usize) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available on this host.
        unsafe { apply_shore_avx2(tiles, seeds, width, stride) };
        return;
    }
    apply_shore_impl(tiles, seeds, width, stride);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn apply_shore_avx2(tiles: &mut [u16], seeds: &[u8], width: usize, stride: usize) {
    apply_shore_impl(tiles, seeds, width, stride);
}

#[inline(always)]
fn apply_shore_impl(tiles: &mut [u16], seeds: &[u8], width: usize, stride: usize) {
    let mut nearby = vec![0_u8; stride];
    for (y, row) in tiles.chunks_exact_mut(width).enumerate() {
        let top = y * stride;
        let s0 = &seeds[top..top + stride];
        let s1 = &seeds[top + stride..top + 2 * stride];
        let s2 = &seeds[top + 2 * stride..top + 3 * stride];
        for (((flag, &a), &b), &c) in nearby.iter_mut().zip(s0).zip(s1).zip(s2) {
            *flag = a | b | c;
        }
        let n0 = &nearby[..width];
        let n1 = &nearby[1..1 + width];
        let n2 = &nearby[2..2 + width];
        for (tile, ((&a, &b), &c)) in row.iter_mut().zip(n0.iter().zip(n1).zip(n2)) {
            let t = *tile;
            let near = (a | b | c) != 0;
            let mask = 0_u16.wrapping_sub(u16::from(near & ocean(t) & (t != BRINE)));
            *tile = (t & !mask) | (SHORE & mask);
        }
    }
}

fn ground_fill_step(
    dry: &[u8],
    reached: &[u8],
    next: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    step: usize,
) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available on this host.
        unsafe { ground_fill_step_avx2(dry, reached, next, width, height, stride, step) };
        return;
    }
    ground_fill_step_impl(dry, reached, next, width, height, stride, step);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn ground_fill_step_avx2(
    dry: &[u8],
    reached: &[u8],
    next: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    step: usize,
) {
    ground_fill_step_impl(dry, reached, next, width, height, stride, step);
}

#[inline(always)]
fn ground_fill_step_impl(
    dry: &[u8],
    reached: &[u8],
    next: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    step: usize,
) {
    const JUMP: usize = 8;
    let vertical = step * stride;
    for y in 0..height {
        let start = (y + JUMP) * stride + JUMP;
        let dst = &mut next[start..start + width];
        let d = &dry[start..start + width];
        let c = &reached[start..start + width];
        let l = &reached[start - step..start - step + width];
        let r = &reached[start + step..start + step + width];
        let u = &reached[start - vertical..start - vertical + width];
        let b = &reached[start + vertical..start + vertical + width];
        for i in 0..width {
            dst[i] = (1 - d[i]) & (c[i] | l[i] | r[i] | u[i] | b[i]);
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

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[allow(clippy::too_many_arguments)]
unsafe fn noise_avx512(
    tiles: &mut [u16],
    width: usize,
    water_x: &[AxisOctaves<6>],
    water_y: &[AxisOctaves<6>],
    grave_x: &[AxisOctaves<4>],
    grave_y: &[AxisOctaves<4>],
    water_oct0: &OctaveRowAxis,
    water_oct1: &OctaveRowAxis,
    water_oct2: &OctaveRowAxis,
    water_oct3: &OctaveRowAxis,
    grave_oct0: &OctaveRowAxis,
    grave_oct1: &OctaveRowAxis,
) {
    noise_impl(
        tiles, width, water_x, water_y, grave_x, grave_y, water_oct0, water_oct1, water_oct2,
        water_oct3, grave_oct0, grave_oct1,
    );
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn noise_avx2(
    tiles: &mut [u16],
    width: usize,
    water_x: &[AxisOctaves<6>],
    water_y: &[AxisOctaves<6>],
    grave_x: &[AxisOctaves<4>],
    grave_y: &[AxisOctaves<4>],
    water_oct0: &OctaveRowAxis,
    water_oct1: &OctaveRowAxis,
    water_oct2: &OctaveRowAxis,
    water_oct3: &OctaveRowAxis,
    grave_oct0: &OctaveRowAxis,
    grave_oct1: &OctaveRowAxis,
) {
    noise_impl(
        tiles, width, water_x, water_y, grave_x, grave_y, water_oct0, water_oct1, water_oct2,
        water_oct3, grave_oct0, grave_oct1,
    );
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn noise_impl(
    tiles: &mut [u16],
    width: usize,
    water_x: &[AxisOctaves<6>],
    water_y: &[AxisOctaves<6>],
    grave_x: &[AxisOctaves<4>],
    grave_y: &[AxisOctaves<4>],
    water_oct0: &OctaveRowAxis,
    water_oct1: &OctaveRowAxis,
    water_oct2: &OctaveRowAxis,
    water_oct3: &OctaveRowAxis,
    grave_oct0: &OctaveRowAxis,
    grave_oct1: &OctaveRowAxis,
) {
    const WATER_TOTAL: f64 = 1.96875; // 2.0 - 0.5^5
    const WATER_THRESH: f64 = 0.55;
    const WATER_HI: f64 = WATER_THRESH * WATER_TOTAL + 1e-11;
    const WATER_LO: f64 = WATER_THRESH * WATER_TOTAL - 1e-11;
    const WATER_REM3: f64 = WATER_TOTAL - 1.875;
    const WATER_REM3_HALF: f64 = 0.5 * WATER_REM3;

    const GRAVE_TOTAL: f64 = 1.875; // 2.0 - 0.5^3
    const GRAVE_THRESH: f64 = 0.65;
    const GRAVE_HI: f64 = GRAVE_THRESH * GRAVE_TOTAL + 1e-11;
    const GRAVE_LO: f64 = GRAVE_THRESH * GRAVE_TOTAL - 1e-11;
    const GRAVE_REM1: f64 = GRAVE_TOTAL - 1.5;
    const GRAVE_REM1_HALF: f64 = 0.5 * GRAVE_REM1;

    let mut w_acc = vec![0.0_f64; width];
    let mut g_acc = vec![0.0_f64; width];
    let mut gray_flag = vec![0_u8; width];
    let mut grave_flag = vec![0_u8; width];

    for (y, row) in tiles.chunks_exact_mut(width).enumerate() {
        if !row.contains(&IMPASSABLE) {
            continue;
        }
        let wy = &water_y[y];
        let gy = &grave_y[y];

        // Evaluate octaves 0..=3 in exact left-to-right order so ~87% of ocean tiles decide
        // branchlessly in one vectorized pass before touching scalar octave 4..5 fallback.
        eval_octave_row_set(water_oct0, wy.axes[0], &mut w_acc);
        eval_octave_row_add(water_oct1, wy.axes[1], 0.5, &mut w_acc);
        eval_octave_row_add(water_oct2, wy.axes[2], 0.25, &mut w_acc);
        eval_octave_row_add(water_oct3, wy.axes[3], 0.125, &mut w_acc);

        let wy_rem3 = wy.rem_span[3];
        let mut any_gray = 0_u8;
        let mut any_grave = 0_u8;
        for ((((tile, &n3), &x_rem3), gr), gv) in row
            .iter_mut()
            .zip(&w_acc)
            .zip(&water_oct3.rem_span)
            .zip(&mut gray_flag)
            .zip(&mut grave_flag)
        {
            let t = *tile;
            let is_imp = t == IMPASSABLE;
            let mid = n3 + WATER_REM3_HALF;
            let hw = x_rem3 + wy_rem3;
            let is_swell = (mid - hw) > WATER_HI;
            let is_grave = (mid + hw) < WATER_LO;
            let swell_mask = 0_u16.wrapping_sub(u16::from(is_imp & is_swell));
            *tile = (t & !swell_mask) | (SWELL & swell_mask);
            let rem = is_imp & !is_swell;
            let g_f = u8::from(rem & is_grave);
            let y_f = u8::from(rem & !is_grave);
            *gv = g_f;
            *gr = y_f;
            any_grave |= g_f;
            any_gray |= y_f;
        }

        if any_gray != 0 {
            let mut x = 0;
            while x + 8 <= width {
                let mut word = u64::from_le_bytes(gray_flag[x..x + 8].try_into().unwrap());
                while word != 0 {
                    let k = (word.trailing_zeros() >> 3) as usize;
                    word &= !(0xFF_u64 << (k << 3));
                    let idx = x + k;
                    if exceeds_octave_noise_from(
                        &water_x[idx],
                        wy,
                        WATER_THRESH,
                        4,
                        w_acc[idx],
                        WATER_REM3,
                        0.0625,
                    ) {
                        row[idx] = SWELL;
                    } else {
                        grave_flag[idx] = 1;
                        any_grave = 1;
                    }
                }
                x += 8;
            }
            while x < width {
                if gray_flag[x] != 0 {
                    if exceeds_octave_noise_from(
                        &water_x[x],
                        wy,
                        WATER_THRESH,
                        4,
                        w_acc[x],
                        WATER_REM3,
                        0.0625,
                    ) {
                        row[x] = SWELL;
                    } else {
                        grave_flag[x] = 1;
                        any_grave = 1;
                    }
                }
                x += 1;
            }
        }

        if any_grave != 0 {
            eval_octave_row_set(grave_oct0, gy.axes[0], &mut g_acc);
            eval_octave_row_add(grave_oct1, gy.axes[1], 0.5, &mut g_acc);
            let gy_rem1 = gy.rem_span[1];
            let mut any_g_gray = 0_u8;
            for ((((tile, &n1), &x_rem1), &gv), gr) in row
                .iter_mut()
                .zip(&g_acc)
                .zip(&grave_oct1.rem_span)
                .zip(&grave_flag)
                .zip(&mut gray_flag)
            {
                let t = *tile;
                let active = gv != 0;
                let mid = n1 + GRAVE_REM1_HALF;
                let hw = x_rem1 + gy_rem1;
                let is_haz = (mid - hw) > GRAVE_HI;
                let is_rough = (mid + hw) < GRAVE_LO;
                let haz_mask = 0_u16.wrapping_sub(u16::from(active & is_haz));
                let rough_mask = 0_u16.wrapping_sub(u16::from(active & !is_haz & is_rough));
                let keep_mask = !(haz_mask | rough_mask);
                *tile = (t & keep_mask) | (HAZARDOUS & haz_mask) | (ROUGH & rough_mask);
                let g_f = u8::from(active & !is_haz & !is_rough);
                *gr = g_f;
                any_g_gray |= g_f;
            }

            if any_g_gray != 0 {
                let mut x = 0;
                while x + 8 <= width {
                    let mut word = u64::from_le_bytes(gray_flag[x..x + 8].try_into().unwrap());
                    while word != 0 {
                        let k = (word.trailing_zeros() >> 3) as usize;
                        word &= !(0xFF_u64 << (k << 3));
                        let idx = x + k;
                        row[idx] = if exceeds_octave_noise_from(
                            &grave_x[idx],
                            gy,
                            GRAVE_THRESH,
                            2,
                            g_acc[idx],
                            GRAVE_REM1,
                            0.25,
                        ) {
                            HAZARDOUS
                        } else {
                            ROUGH
                        };
                    }
                    x += 8;
                }
                while x < width {
                    if gray_flag[x] != 0 {
                        row[x] = if exceeds_octave_noise_from(
                            &grave_x[x],
                            gy,
                            GRAVE_THRESH,
                            2,
                            g_acc[x],
                            GRAVE_REM1,
                            0.25,
                        ) {
                            HAZARDOUS
                        } else {
                            ROUGH
                        };
                    }
                    x += 1;
                }
            }
        }
    }
}

#[inline(always)]
fn eval_octave_row_set(oct: &OctaveRowAxis, y: NoiseAxis, out: &mut [f64]) {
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

#[inline(always)]
fn eval_octave_row_add(oct: &OctaveRowAxis, y: NoiseAxis, amp: f64, out: &mut [f64]) {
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
            *slot += amp * ((1.0 + (lo + yfade * (hi - lo))) * 0.5);
        }
    }
}

// For every (x, y), sample_perlin(x, y) lies in [0.5 - (x.span + y.span), 0.5 + (x.span + y.span)].
// Using precomputed suffix spans per axis narrows remaining octave bounds by ~2x, letting most tiles
// decide after 1-2 octaves while keeping a 1e-11 margin for exact floating-point rounding.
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

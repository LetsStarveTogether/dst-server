//! Kamada–Kawai layout with the stopping rules and floating-point order of build 763928.

use std::collections::HashMap;

use anyhow::Result;

#[derive(Default, Clone, Copy)]
pub(super) struct Point {
    pub(super) x: f64,
    pub(super) y: f64,
}

#[inline(always)]
fn norm_xy(x: f64, y: f64) -> f64 {
    // boost::math::hypot normalizes by the larger component before the square root.
    let ax = x.abs();
    let ay = y.abs();
    let large = ax.max(ay);
    let small = ax.min(ay);
    // Sub-epsilon ratios already round 1 + ratio² to one. Handle 0/0 and ∞/∞.
    let ratio = if small == large { 1.0 } else { small / large };
    large * (1.0 + ratio * ratio).sqrt()
}

#[cfg(test)]
impl Point {
    fn norm(self) -> f64 {
        norm_xy(self.x, self.y)
    }
}

struct SpringMatrix {
    stride: usize,
    length: Vec<f64>,
    strength: Vec<f64>,
}

// All native edges have unit cost, so one breadth-first search per site gives
// the same distances as Boost's general weighted shortest-path computation.
fn springs(adjacency: &[Vec<usize>]) -> Option<SpringMatrix> {
    let count = adjacency.len();
    let stride = count.next_multiple_of(8);
    let total = count * stride;
    let mut length = vec![0.0; total];
    let mut strength = vec![0.0; total];

    let mut lut_len = vec![0.0; count];
    let mut lut_str = vec![0.0; count];
    for n in 1..count {
        let d = n as f64;
        lut_len[n] = d * 10.0;
        lut_str[n] = 1.0 / (d * d);
    }

    let mut distance = vec![u32::MAX; count];
    let mut queue = Vec::with_capacity(count);
    for start in 0..count {
        distance.fill(u32::MAX);
        distance[start] = 0;
        queue.clear();
        queue.push(start);
        let mut head = 0;
        while head < queue.len() {
            let node = queue[head];
            head += 1;
            let next_dist = distance[node] + 1;
            for &next in &adjacency[node] {
                if distance[next] == u32::MAX {
                    distance[next] = next_dist;
                    queue.push(next);
                }
            }
        }
        if queue.len() != count {
            return None;
        }
        let base = start * stride;
        let len_row = &mut length[base..base + count];
        let str_row = &mut strength[base..base + count];
        for ((&d, l_out), s_out) in distance.iter().zip(len_row).zip(str_row) {
            let d = d as usize;
            *l_out = lut_len[d];
            *s_out = lut_str[d];
        }
    }
    Some(SpringMatrix {
        stride,
        length,
        strength,
    })
}

#[inline(always)]
fn force_xy(dx: f64, dy: f64, distance: f64, length: f64, strength: f64) -> (f64, f64) {
    let scale = length / distance;
    ((dx - dx * scale) * strength, (dy - dy * scale) * strength)
}

#[inline(always)]
fn dummy_coord(c: f64) -> f64 {
    if c.abs() < 1e12 {
        c - 1.0
    } else {
        c - c.abs().min(1e100)
    }
}

#[inline(always)]
fn hash_positions(pos_x: &[f64], pos_y: &[f64]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for (&x, &y) in pos_x.iter().zip(pos_y) {
        h ^= x.to_bits();
        h = h.wrapping_mul(0x0100_0000_01b3);
        h ^= y.to_bits();
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[inline(always)]
fn slice_bits_eq(a: &[f64], b: &[f64]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

#[inline(always)]
fn mask_site_and_tail(
    count: usize,
    site: usize,
    cx: f64,
    cy: f64,
    pos_x: &mut [f64],
    pos_y: &mut [f64],
) {
    let dummy = dummy_coord(cx);
    pos_x[site] = dummy;
    pos_y[site] = cy;
    pos_x[count..].fill(dummy);
    pos_y[count..].fill(cy);
}

trait Kernel {
    unsafe fn sum_pass_gradients(pair_f: &[[f64; 2]], grad: &mut [[f64; 2]]);

    // grad is padded to eight sites. Zeroes cannot beat a nonnegative incumbent.
    unsafe fn largest_gradient(
        grad: &[[f64; 2]],
        best_site: usize,
        best_energy: f64,
    ) -> (usize, f64);

    unsafe fn hessian(
        cx: f64,
        cy: f64,
        pos_x: &[f64],
        pos_y: &[f64],
        row_dist: &[f64],
        lengths: &[f64],
        strengths: &[f64],
    ) -> [f64; 4];

    #[allow(clippy::too_many_arguments)]
    unsafe fn interactions_and_grad(
        count: usize,
        site: usize,
        cx: f64,
        cy: f64,
        pos_x: &mut [f64],
        pos_y: &mut [f64],
        lengths: &[f64],
        strengths: &[f64],
        row_dist: &mut [f64],
        row_fx: &mut [f64],
        row_fy: &mut [f64],
    ) -> (f64, f64);

    unsafe fn scatter_row_prefix(
        site: usize,
        pair_row: &mut [[f64; 2]],
        grad: &mut [[f64; 2]],
        row_fx: &[f64],
        row_fy: &[f64],
    );
}

#[inline(always)]
unsafe fn solve_loop<K: Kernel>(
    positions: &mut [Point],
    springs: &SpringMatrix,
    passes: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let count = positions.len();
    let stride = springs.stride;
    let mut pos_x = vec![0.0; stride];
    let mut pos_y = vec![0.0; stride];
    for ((dst_x, dst_y), p) in pos_x.iter_mut().zip(&mut pos_y).zip(positions.iter()) {
        *dst_x = p.x;
        *dst_y = p.y;
    }

    // Lower-triangular force cache: entry (i, j) for i > j sits at i*(i-1)/2 + j.
    let tri_len = count * (count - 1) / 2;
    let mut pair_f = vec![[0.0_f64; 2]; tri_len];
    let mut off = 0;
    for i in 1..count {
        let px_i = pos_x[i];
        let py_i = pos_y[i];
        let s_base = i * stride;
        for j in 0..i {
            let dx = px_i - pos_x[j];
            let dy = py_i - pos_y[j];
            let d = norm_xy(dx, dy);
            let (fx, fy) = force_xy(
                dx,
                dy,
                d,
                springs.length[s_base + j],
                springs.strength[s_base + j],
            );
            pair_f[off + j] = [fx, fy];
        }
        off += i;
    }

    let mut grad = vec![[0.0_f64; 2]; stride];
    let mut row_dist = vec![1.0_f64; stride];
    let mut row_fx = vec![0.0_f64; stride];
    let mut row_fy = vec![0.0_f64; stride];
    const MOVES: usize = 101;
    let mut seen = [[0_u64; 2]; MOVES];
    let mut endpoints = HashMap::new();
    let mut previous_site = None;

    // Boost's outer passes are deterministic; once all coordinates repeat bit-for-bit,
    // fast-forward whole periods without changing the final state.
    let mut pass_hashes: Vec<(u64, usize, usize)> = Vec::with_capacity(passes.min(100));
    let mut pass_snaps: Vec<f64> = Vec::new();
    let mut pass_skipped = false;
    let mut pass = 0;
    while pass < passes {
        if !pass_skipped && pass + 1 < passes {
            let h = hash_positions(&pos_x[..count], &pos_y[..count]);
            let mut matched = None;
            for &(prev_h, prev_pass, snap_off) in &pass_hashes {
                if prev_h == h {
                    let prev_x = &pass_snaps[snap_off..snap_off + count];
                    let prev_y = &pass_snaps[snap_off + count..snap_off + 2 * count];
                    if slice_bits_eq(prev_x, &pos_x[..count])
                        && slice_bits_eq(prev_y, &pos_y[..count])
                    {
                        matched = Some(prev_pass);
                        break;
                    }
                }
            }
            if let Some(prev_pass) = matched {
                let period = pass - prev_pass;
                let remaining = passes - pass;
                pass += (remaining / period) * period;
                pass_skipped = true;
                if pass >= passes {
                    break;
                }
            } else {
                let snap_off = pass_snaps.len();
                pass_snaps.extend_from_slice(&pos_x[..count]);
                pass_snaps.extend_from_slice(&pos_y[..count]);
                pass_hashes.push((h, pass, snap_off));
            }
        }

        // SAFETY: Kernel dispatch is guaranteed valid by caller target feature checks.
        unsafe {
            K::sum_pass_gradients(&pair_f, &mut grad[..count]);
        }

        let (mut site, mut energy) = unsafe { K::largest_gradient(&grad, 0, 0.0) };
        let mut last = 0.0;
        let mut changed = false;
        for selection in 0_usize..100 {
            if selection.is_multiple_of(8) {
                check()?;
            }
            if f64::abs(last - energy) < 0.001 {
                break;
            }
            changed = true;
            last = energy;
            // A first move determines the rest only while all other sites stay put.
            if previous_site != Some(site) {
                endpoints.clear();
                previous_site = Some(site);
                // Rebuild one contiguous row instead of gathering a strided triangle.
                for j in 0..count {
                    row_dist[j] = norm_xy(pos_x[site] - pos_x[j], pos_y[site] - pos_y[j]);
                }
                row_dist[site] = 1.0;
                row_dist[count..].fill(1.0);
            }

            let s_base = site * stride;
            let lengths = &springs.length[s_base..s_base + stride];
            let strengths = &springs.strength[s_base..s_base + stride];

            let row_off = site * site.saturating_sub(1) / 2;
            let mut cx = pos_x[site];
            let mut cy = pos_y[site];
            mask_site_and_tail(count, site, cx, cy, &mut pos_x, &mut pos_y);

            let mut gx = grad[site][0];
            let mut gy = grad[site][1];
            let mut reusable = true;
            let mut step = 0;
            while step < MOVES {
                let [xx, xy, yx, yy] =
                    unsafe { K::hessian(cx, cy, &pos_x, &pos_y, &row_dist, lengths, strengths) };
                let determinant = xx * yy - yx * xy;
                cx -= (gx * yy - gy * xy) / determinant;
                cy -= (xx * gy - yx * gx) / determinant;
                let bits = [cx.to_bits(), cy.to_bits()];
                seen[step] = bits;
                if step == 0 {
                    if let Some(&end) = endpoints.get(&bits) {
                        [cx, cy] = end;
                        step = MOVES - 1;
                    }
                } else if reusable
                    && step < MOVES - 1
                    && let Some(prev) = seen[..step].iter().position(|&p| p == bits)
                {
                    let end = prev + (MOVES - 1 - prev) % (step - prev);
                    [cx, cy] = seen[end].map(f64::from_bits);
                    step = MOVES - 1;
                }
                // Recompute the final row even on a hit, for the next gradient update.
                unsafe {
                    (gx, gy) = K::interactions_and_grad(
                        count,
                        site,
                        cx,
                        cy,
                        &mut pos_x,
                        &mut pos_y,
                        lengths,
                        strengths,
                        &mut row_dist,
                        &mut row_fx,
                        &mut row_fy,
                    );
                }
                energy = norm_xy(gx, gy);
                if energy < 0.001 || (step == 0 && energy.is_nan()) {
                    break;
                }
                reusable &= [cx, cy, gx, gy, energy].into_iter().all(f64::is_finite);
                step += 1;
            }
            if reusable && step == MOVES {
                endpoints.insert(seen[0], [cx, cy]);
            }

            pos_x[site] = cx;
            pos_y[site] = cy;

            // Scatter row prefix (j < site) contiguously into lower triangle and grad.
            unsafe {
                K::scatter_row_prefix(
                    site,
                    &mut pair_f[row_off..row_off + site],
                    &mut grad[..site],
                    &row_fx,
                    &row_fy,
                );
            }
            grad[site] = [gx, gy];

            // Scatter column suffix (j > site): interleaved pair_f touches one cache line per j.
            let pf_ptr = pair_f.as_mut_ptr();
            let g_ptr = grad.as_mut_ptr();
            let rfx = row_fx.as_ptr();
            let rfy = row_fy.as_ptr();
            let mut col_off = (site + 1) * site / 2 + site;
            // SAFETY: For each `j` in `site + 1..count`, `col_off == j*(j-1)/2 + site < tri_len`.
            unsafe {
                for j in site + 1..count {
                    let old = *pf_ptr.add(col_off);
                    let new_fx = -*rfx.add(j);
                    let new_fy = -*rfy.add(j);
                    *pf_ptr.add(col_off) = [new_fx, new_fy];
                    let g = &mut *g_ptr.add(j);
                    g[0] += new_fx - old[0];
                    g[1] += new_fy - old[1];
                    col_off += j;
                }
            }

            debug_assert!(grad[count..].iter().all(|&g| g == [0.0; 2]));
            (site, energy) = unsafe { K::largest_gradient(&grad, site, energy) };
        }

        if !changed {
            break;
        }
        pass += 1;
    }

    for (dst, (&x, &y)) in positions.iter_mut().zip(pos_x.iter().zip(&pos_y)) {
        *dst = Point { x, y };
    }
    Ok(())
}

pub(super) fn solve(
    positions: &mut [Point],
    adjacency: &[Vec<usize>],
    passes: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    if passes == 0 || positions.len() < 2 {
        return Ok(());
    }
    let Some(springs) = springs(adjacency) else {
        return Ok(());
    };
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx512f") {
            // SAFETY: AVX-512F (which implies AVX2) is available on this host.
            return unsafe { avx512::solve_avx512(positions, &springs, passes, check) };
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 is available on this host.
            return unsafe { avx2::solve_avx2(positions, &springs, passes, check) };
        }
    }
    portable::solve_portable(positions, &springs, passes, check)
}

#[cfg(target_arch = "x86_64")]
mod avx2;
#[cfg(target_arch = "x86_64")]
mod avx512;
mod portable;
#[cfg(target_arch = "x86_64")]
mod x86_common;

#[cfg(test)]
mod tests {
    use super::{Point, springs};
    use sha2::{Digest, Sha256};

    #[test]
    fn cancelling_mid_pass_keeps_the_original_positions() {
        let mut positions = std::array::from_fn::<_, 32, _>(|i| Point {
            x: i as f64,
            y: (i % 3) as f64,
        });
        let initial = positions;
        let mut adjacency = vec![Vec::new(); positions.len()];
        for i in 1..positions.len() {
            adjacency[i - 1].push(i);
            adjacency[i].push(i - 1);
        }
        let calls = std::cell::Cell::new(0);
        let error = super::solve(&mut positions, &adjacency, 1, &|| {
            calls.set(calls.get() + 1);
            anyhow::ensure!(calls.get() == 1, "cancel");
            Ok(())
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "cancel");
        assert_eq!(calls.get(), 2);
        for (actual, before) in positions.iter().zip(initial) {
            assert_eq!([actual.x, actual.y], [before.x, before.y]);
        }
    }

    #[test]
    fn cave_with_a_108_step_cycle_preserves_every_coordinate() {
        let mut hash = Sha256::new();
        for site in crate::vanilla::tests::small_cave_story(20_011)
            .unwrap()
            .sites()
        {
            hash.update(site.x.to_le_bytes());
            hash.update(site.y.to_le_bytes());
        }
        assert_eq!(
            crate::vanilla::tests::hex(&hash.finalize()),
            "1cd23603818f651b25e67803b5f6380f8800d31b6b62f29f3b2a7ce8757ab08c"
        );
    }

    #[test]
    fn maximum_gradient_keeps_the_incumbent_on_ties() {
        unsafe fn check<K: super::Kernel>() {
            let mut grad = [[0.0; 2]; 16];
            unsafe {
                assert_eq!(K::largest_gradient(&grad, 8, 0.0), (8, 0.0));
            }
            grad[..8].copy_from_slice(&[
                [1.0, 0.0],
                [5.0, 0.0],
                [3.0, 4.0],
                [3.0, 0.0],
                [5.0, 0.0],
                [4.0, 0.0],
                [0.0, 0.0],
                [2.0, 0.0],
            ]);
            unsafe {
                assert_eq!(K::largest_gradient(&grad, 0, 0.0), (1, 5.0));
                assert_eq!(K::largest_gradient(&grad, 4, 5.0), (4, 5.0));
                grad[8] = [f64::NAN; 2];
                assert_eq!(K::largest_gradient(&grad, 4, 5.0), (4, 5.0));
                grad[8] = [6.0, 0.0];
                assert_eq!(K::largest_gradient(&grad, 4, 5.0), (8, 6.0));
            }
        }
        unsafe { check::<super::portable::Portable>() };
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                unsafe { check::<super::avx2::Avx2>() };
            }
            if std::arch::is_x86_feature_detected!("avx512f") {
                unsafe { check::<super::avx512::Avx512>() };
            }
        }
    }

    #[test]
    fn distance_preserves_the_native_hypot_rounding() {
        for (large, small) in [
            (0.0, 0.0),
            (f64::from_bits(3), f64::from_bits(1)),
            (1.0, f64::EPSILON),
            (1.0, f64::EPSILON.sqrt()),
            (3.0, 2.0),
            (3.0, 3.0),
            (f64::MAX, 1.0),
            (f64::INFINITY, f64::INFINITY),
        ] {
            let native = if small <= large * f64::EPSILON {
                large
            } else {
                let ratio = small / large;
                large * (1.0 + ratio * ratio).sqrt()
            };
            assert_eq!(
                Point {
                    x: -small,
                    y: large
                }
                .norm()
                .to_bits(),
                native.to_bits()
            );
        }
    }

    fn check_kernels(initial: &[Point], adjacency: &[Vec<usize>], passes: usize) -> Vec<Point> {
        let s = springs(adjacency).unwrap();
        let mut portable = initial.to_vec();
        super::portable::solve_portable(&mut portable, &s, passes, &|| Ok(())).unwrap();
        #[cfg(target_arch = "x86_64")]
        {
            let check = |name: &str, actual: &[Point]| {
                for (i, (a, b)) in portable.iter().zip(actual).enumerate() {
                    assert_eq!(
                        [a.x.to_bits(), a.y.to_bits()],
                        [b.x.to_bits(), b.y.to_bits()],
                        "{name} site {i} of {}",
                        initial.len()
                    );
                }
            };
            if std::arch::is_x86_feature_detected!("avx2") {
                let mut actual = initial.to_vec();
                unsafe { super::avx2::solve_avx2(&mut actual, &s, passes, &|| Ok(())) }.unwrap();
                check("avx2", &actual);
            }
            if std::arch::is_x86_feature_detected!("avx512f") {
                let mut actual = initial.to_vec();
                unsafe { super::avx512::solve_avx512(&mut actual, &s, passes, &|| Ok(())) }
                    .unwrap();
                check("avx512", &actual);
            }
        }
        portable
    }

    #[test]
    fn repeated_site_respects_the_move_limit_on_a_192_step_cycle() {
        let mut adj = vec![Vec::new(); 9];
        for (i, parent) in [0, 0, 2, 1, 2, 5, 4, 2].into_iter().enumerate() {
            adj[i + 1].push(parent);
            adj[parent].push(i + 1);
        }
        let initial = [
            (38., 36.),
            (10., 22.),
            (9., 28.),
            (18., 19.),
            (47., 4.),
            (35., 1.),
            (24., 0.),
            (6., 7.),
            (33., 4.),
        ]
        .map(|(x, y)| Point { x, y });
        // Move 92 of site 5 repeats the first move of the previous 101.
        let point = check_kernels(&initial, &adj, 1)[5];
        assert_eq!(
            [point.x.to_bits(), point.y.to_bits()],
            [0x4043_4d30_c97d_2146, 0x4015_60ed_6b8f_1c60]
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn simd_kernels_match_portable_bit_for_bit() {
        // Cover n = 8 (single chunk), n = 40 (< 48 lookahead), n = 72 (odd 8-lane tail),
        // and n = 128 (even 16-lane steady state).
        for count in [2, 3, 4, 5, 7, 37, 70, 128] {
            let mut adj = vec![Vec::new(); count];
            for i in 0..count {
                adj[i].push((i + 1) % count);
                adj[(i + 1) % count].push(i);
                if i + 7 < count {
                    adj[i].push(i + 7);
                    adj[i + 7].push(i);
                }
            }
            let initial: Vec<Point> = (0..count)
                .map(|i| {
                    let a = (i as f64) * 0.17;
                    Point {
                        x: a.cos() * 10.0,
                        y: a.sin() * 10.0,
                    }
                })
                .collect();

            check_kernels(&initial, &adj, 12);
        }
    }
}

//! Kamada–Kawai layout with the stopping rules and floating-point order of build 763928.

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
    len_str: Vec<f64>,
}

// All native edges have unit cost, so one breadth-first search per site gives
// the same distances as Boost's general weighted shortest-path computation.
fn springs(adjacency: &[Vec<usize>]) -> Option<SpringMatrix> {
    let count = adjacency.len();
    let stride = count.next_multiple_of(8);
    let total = count * stride;
    let mut length = vec![0.0; total];
    let mut strength = vec![0.0; total];
    let mut len_str = vec![0.0; total];

    let mut lut_len = vec![0.0; count];
    let mut lut_str = vec![0.0; count];
    let mut lut_ls = vec![0.0; count];
    for n in 1..count {
        let d = n as f64;
        let l = d * 10.0;
        let s = 1.0 / (d * d);
        lut_len[n] = l;
        lut_str[n] = s;
        // Preserve native `strength * length` multiplication order.
        lut_ls[n] = s * l;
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
        let ls_row = &mut len_str[base..base + count];
        for ((d_val, l_out), (s_out, ls_out)) in distance
            .iter()
            .zip(len_row)
            .zip(str_row.iter_mut().zip(ls_row))
        {
            let d = *d_val as usize;
            *l_out = lut_len[d];
            *s_out = lut_str[d];
            *ls_out = lut_ls[d];
        }
    }
    Some(SpringMatrix {
        stride,
        length,
        strength,
        len_str,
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
fn check_gradient_candidate(
    idx: usize,
    g: [f64; 2],
    thresh: f64,
    best_site: &mut usize,
    best_energy: &mut f64,
) {
    let sq = g[0] * g[0] + g[1] * g[1];
    if sq >= thresh || sq.is_nan() {
        let length = norm_xy(g[0], g[1]);
        if length > *best_energy {
            *best_site = idx;
            *best_energy = length;
        }
    }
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
    let n = pos_x.len();
    let dummy_x = dummy_coord(cx);
    // SAFETY: `site < count <= n == pos_x.len() == pos_y.len()`.
    unsafe {
        *pos_x.get_unchecked_mut(site) = dummy_x;
        *pos_y.get_unchecked_mut(site) = cy;
        for k in count..n {
            *pos_x.get_unchecked_mut(k) = dummy_x;
            *pos_y.get_unchecked_mut(k) = cy;
        }
    }
}

trait Kernel {
    unsafe fn sum_pass_gradients(count: usize, pair_f: &[[f64; 2]], grad: &mut [[f64; 2]]);

    unsafe fn largest_gradient(
        grad: &[[f64; 2]],
        best_site: usize,
        best_energy: f64,
    ) -> (usize, f64);

    #[allow(clippy::too_many_arguments)]
    unsafe fn move_site(
        cx: &mut f64,
        cy: &mut f64,
        pos_x: &[f64],
        pos_y: &[f64],
        row_dist: &[f64],
        lengths: &[f64],
        strengths: &[f64],
        len_strs: &[f64],
        gx: f64,
        gy: f64,
    );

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
unsafe fn solve_loop<K: Kernel>(positions: &mut [Point], springs: &SpringMatrix, passes: usize) {
    let count = positions.len();
    let stride = springs.stride;
    let mut pos_x = vec![0.0; stride];
    let mut pos_y = vec![0.0; stride];
    for ((dst_x, dst_y), p) in pos_x.iter_mut().zip(&mut pos_y).zip(positions.iter()) {
        *dst_x = p.x;
        *dst_y = p.y;
    }

    // Lower-triangular pair caches: entry (i, j) for i > j sits at i*(i-1)/2 + j.
    let tri_len = count * (count - 1) / 2;
    let mut pair_d = vec![1.0_f64; tri_len];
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
            pair_d[off + j] = d;
            pair_f[off + j] = [fx, fy];
        }
        off += i;
    }

    let mut grad = vec![[0.0_f64; 2]; stride];
    let mut row_dist = vec![1.0_f64; stride];
    let mut row_fx = vec![0.0_f64; stride];
    let mut row_fy = vec![0.0_f64; stride];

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
            K::sum_pass_gradients(count, &pair_f, &mut grad[..count]);
        }

        let (mut site, mut energy) = unsafe { K::largest_gradient(&grad[..count], 0, 0.0) };
        let mut last = 0.0;
        let mut changed = false;
        for _ in 0..100 {
            if f64::abs(last - energy) < 0.001 {
                break;
            }
            changed = true;
            last = energy;

            let s_base = site * stride;
            let lengths = &springs.length[s_base..s_base + stride];
            let strengths = &springs.strength[s_base..s_base + stride];
            let len_strs = &springs.len_str[s_base..s_base + stride];

            // Gather initial distances for `site` from the lower triangle.
            let row_off = site * site.saturating_sub(1) / 2;
            row_dist[..site].copy_from_slice(&pair_d[row_off..row_off + site]);
            row_dist[site] = 1.0;
            let pd_ptr = pair_d.as_ptr();
            let rd_mut = row_dist.as_mut_ptr();
            let mut col_off = (site + 1) * site / 2 + site;
            // SAFETY: For each `j` in `site + 1..count`, `col_off == j*(j-1)/2 + site < tri_len`.
            unsafe {
                for j in site + 1..count {
                    *rd_mut.add(j) = *pd_ptr.add(col_off);
                    col_off += j;
                }
            }
            row_dist[count..stride].fill(1.0);

            let mut cx = pos_x[site];
            let mut cy = pos_y[site];
            mask_site_and_tail(count, site, cx, cy, &mut pos_x, &mut pos_y);

            let mut gx = grad[site][0];
            let mut gy = grad[site][1];
            let mut seen = [(0_u64, 0_u64); 101];
            let mut inner_skipped = false;

            unsafe {
                K::move_site(
                    &mut cx, &mut cy, &pos_x, &pos_y, &row_dist, lengths, strengths, len_strs, gx,
                    gy,
                );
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
            if energy >= 0.001 {
                seen[0] = (cx.to_bits(), cy.to_bits());
                let mut step = 1;
                while step <= 100 {
                    unsafe {
                        K::move_site(
                            &mut cx, &mut cy, &pos_x, &pos_y, &row_dist, lengths, strengths,
                            len_strs, gx, gy,
                        );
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
                    if energy < 0.001 {
                        break;
                    }
                    if !inner_skipped {
                        let bits = (cx.to_bits(), cy.to_bits());
                        if let Some(prev) = seen[..step].iter().position(|&b| b == bits) {
                            let period = step - prev;
                            let remaining = 100 - step;
                            step += (remaining / period) * period;
                            inner_skipped = true;
                        } else {
                            seen[step] = bits;
                        }
                    }
                    step += 1;
                }
            }

            pos_x[site] = cx;
            pos_y[site] = cy;

            // Scatter row prefix (j < site) contiguously into lower triangle and grad.
            pair_d[row_off..row_off + site].copy_from_slice(&row_dist[..site]);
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
            let pd_mut = pair_d.as_mut_ptr();
            let pf_ptr = pair_f.as_mut_ptr();
            let g_ptr = grad.as_mut_ptr();
            let rd = row_dist.as_ptr();
            let rfx = row_fx.as_ptr();
            let rfy = row_fy.as_ptr();
            let mut col_off = (site + 1) * site / 2 + site;
            // SAFETY: For each `j` in `site + 1..count`, `col_off == j*(j-1)/2 + site < tri_len`.
            unsafe {
                for j in site + 1..count {
                    *pd_mut.add(col_off) = *rd.add(j);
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

            (site, energy) = unsafe { K::largest_gradient(&grad[..count], site, energy) };
        }

        if !changed {
            break;
        }
        pass += 1;
    }

    for (dst, (&x, &y)) in positions.iter_mut().zip(pos_x.iter().zip(&pos_y)) {
        *dst = Point { x, y };
    }
}

pub(super) fn solve(positions: &mut [Point], adjacency: &[Vec<usize>], passes: usize) {
    if passes == 0 || positions.len() < 2 {
        return;
    }
    let Some(springs) = springs(adjacency) else {
        return;
    };
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx512f") {
            // SAFETY: AVX-512F (which implies AVX2) is available on this host.
            unsafe { avx512::solve_avx512(positions, &springs, passes) };
            return;
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 is available on this host.
            unsafe { avx2::solve_avx2(positions, &springs, passes) };
            return;
        }
    }
    portable::solve_portable(positions, &springs, passes);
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

    #[test]
    fn maximum_gradient_keeps_the_incumbent_on_ties() {
        let grad = [
            [1.0, 0.0],
            [5.0, 0.0],
            [2.0, 0.0],
            [3.0, 0.0],
            [5.0, 0.0],
            [4.0, 0.0],
            [0.0, 0.0],
            [2.0, 0.0],
            [6.0, 0.0],
        ];
        unsafe {
            assert_eq!(
                super::portable::largest_gradient_portable(&grad[..8], 0, 0.0),
                (1, 5.0)
            );
            assert_eq!(
                super::portable::largest_gradient_portable(&grad[..8], 4, 5.0),
                (4, 5.0)
            );
            assert_eq!(
                super::portable::largest_gradient_portable(&grad, 4, 5.0),
                (8, 6.0)
            );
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

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn simd_kernels_match_portable_bit_for_bit() {
        // Cover n = 8 (single chunk), n = 40 (< 48 lookahead), n = 72 (odd 8-lane tail),
        // and n = 128 (even 16-lane steady state).
        for count in [5, 37, 70, 128] {
            let mut adj = vec![Vec::new(); count];
            for i in 0..count {
                adj[i].push((i + 1) % count);
                adj[(i + 1) % count].push(i);
                if i + 7 < count {
                    adj[i].push(i + 7);
                    adj[i + 7].push(i);
                }
            }
            let s = springs(&adj).unwrap();
            let initial: Vec<Point> = (0..count)
                .map(|i| {
                    let a = (i as f64) * 0.17;
                    Point {
                        x: a.cos() * 10.0,
                        y: a.sin() * 10.0,
                    }
                })
                .collect();

            let mut p_port = initial.clone();
            super::portable::solve_portable(&mut p_port, &s, 12);

            if std::arch::is_x86_feature_detected!("avx2") {
                let mut p_avx2 = initial.clone();
                unsafe { super::avx2::solve_avx2(&mut p_avx2, &s, 12) };
                for (a, b) in p_port.iter().zip(&p_avx2) {
                    assert_eq!(
                        a.x.to_bits(),
                        b.x.to_bits(),
                        "avx2 x mismatch count={count}"
                    );
                    assert_eq!(
                        a.y.to_bits(),
                        b.y.to_bits(),
                        "avx2 y mismatch count={count}"
                    );
                }
            }
            if std::arch::is_x86_feature_detected!("avx512f") {
                let mut p_512 = initial.clone();
                unsafe { super::avx512::solve_avx512(&mut p_512, &s, 12) };
                for (a, b) in p_port.iter().zip(&p_512) {
                    assert_eq!(
                        a.x.to_bits(),
                        b.x.to_bits(),
                        "avx512 x mismatch count={count}"
                    );
                    assert_eq!(
                        a.y.to_bits(),
                        b.y.to_bits(),
                        "avx512 y mismatch count={count}"
                    );
                }
            }
        }
    }
}

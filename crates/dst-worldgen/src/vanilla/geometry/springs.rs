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
mod x86_common {
    use std::arch::x86_64::*;

    /// Transpose four 4-lane rows `[xx, xy, yx, yy]` and accumulate in exact `0..4` lane order.
    #[inline(always)]
    pub(super) unsafe fn fold_4x4(
        mut acc: __m256d,
        r0: __m256d,
        r1: __m256d,
        r2: __m256d,
        r3: __m256d,
    ) -> __m256d {
        unsafe {
            let t0 = _mm256_unpacklo_pd(r0, r1);
            let t1 = _mm256_unpackhi_pd(r0, r1);
            let t2 = _mm256_unpacklo_pd(r2, r3);
            let t3 = _mm256_unpackhi_pd(r2, r3);
            acc = _mm256_add_pd(acc, _mm256_permute2f128_pd::<0x20>(t0, t2));
            acc = _mm256_add_pd(acc, _mm256_permute2f128_pd::<0x20>(t1, t3));
            acc = _mm256_add_pd(acc, _mm256_permute2f128_pd::<0x31>(t0, t2));
            _mm256_add_pd(acc, _mm256_permute2f128_pd::<0x31>(t1, t3))
        }
    }

    /// Accumulate 8 `[fx, fy]` pairs from L1 buffers in exact `0..8` lane order.
    #[inline(always)]
    pub(super) unsafe fn accum_grad_8(
        mut gx: f64,
        mut gy: f64,
        pfx: *const f64,
        pfy: *const f64,
        i: usize,
    ) -> (f64, f64) {
        unsafe {
            gx += *pfx.add(i);
            gy += *pfy.add(i);
            gx += *pfx.add(i + 1);
            gy += *pfy.add(i + 1);
            gx += *pfx.add(i + 2);
            gy += *pfy.add(i + 2);
            gx += *pfx.add(i + 3);
            gy += *pfy.add(i + 3);
            gx += *pfx.add(i + 4);
            gy += *pfy.add(i + 4);
            gx += *pfx.add(i + 5);
            gy += *pfy.add(i + 5);
            gx += *pfx.add(i + 6);
            gy += *pfy.add(i + 6);
            gx += *pfx.add(i + 7);
            gy += *pfy.add(i + 7);
        }
        (gx, gy)
    }

    /// Finish the 4x4 lower-triangular corner for rows `i..i+4` in exact row/column order.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn finish_corner_4(
        pf: *const f64,
        pg: *mut f64,
        i: usize,
        r1: usize,
        r2: usize,
        r3: usize,
        mut a0: __m128d,
        mut a1: __m128d,
        mut a2: __m128d,
        mut a3: __m128d,
    ) {
        unsafe {
            let ii = 2 * i;
            let f10 = _mm_loadu_pd(pf.add(r1 + ii));
            let f20 = _mm_loadu_pd(pf.add(r2 + ii));
            let f21 = _mm_loadu_pd(pf.add(r2 + ii + 2));
            let f30 = _mm_loadu_pd(pf.add(r3 + ii));
            let f31 = _mm_loadu_pd(pf.add(r3 + ii + 2));
            let f32 = _mm_loadu_pd(pf.add(r3 + ii + 4));

            a0 = _mm_sub_pd(_mm_sub_pd(_mm_sub_pd(a0, f10), f20), f30);
            a1 = _mm_sub_pd(_mm_sub_pd(_mm_add_pd(a1, f10), f21), f31);
            a2 = _mm_sub_pd(_mm_add_pd(_mm_add_pd(a2, f20), f21), f32);
            a3 = _mm_add_pd(_mm_add_pd(_mm_add_pd(a3, f30), f31), f32);

            _mm_storeu_pd(pg.add(ii), a0);
            _mm_storeu_pd(pg.add(ii + 2), a1);
            _mm_storeu_pd(pg.add(ii + 4), a2);
            _mm_storeu_pd(pg.add(ii + 6), a3);
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod avx512 {
    use super::x86_common::{accum_grad_8, finish_corner_4, fold_4x4};
    use super::*;
    use std::arch::x86_64::*;

    struct Avx512;

    #[inline(always)]
    unsafe fn fold_8x4(
        acc: __m256d,
        xx: __m512d,
        xy: __m512d,
        yx: __m512d,
        yy: __m512d,
    ) -> __m256d {
        unsafe {
            let acc = fold_4x4(
                acc,
                _mm512_castpd512_pd256(xx),
                _mm512_castpd512_pd256(xy),
                _mm512_castpd512_pd256(yx),
                _mm512_castpd512_pd256(yy),
            );
            fold_4x4(
                acc,
                _mm512_extractf64x4_pd::<1>(xx),
                _mm512_extractf64x4_pd::<1>(xy),
                _mm512_extractf64x4_pd::<1>(yx),
                _mm512_extractf64x4_pd::<1>(yy),
            )
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn interact_chunk_8(
        i: usize,
        vcx: __m512d,
        vcy: __m512d,
        one: __m512d,
        sqrt2: __m512d,
        abs_mask: __m512i,
        px: *const f64,
        py: *const f64,
        pl: *const f64,
        ps: *const f64,
        pd: *mut f64,
        pfx: *mut f64,
        pfy: *mut f64,
    ) {
        unsafe {
            let x = _mm512_sub_pd(vcx, _mm512_loadu_pd(px.add(i)));
            let y = _mm512_sub_pd(vcy, _mm512_loadu_pd(py.add(i)));
            let ax = _mm512_castsi512_pd(_mm512_and_epi64(_mm512_castpd_si512(x), abs_mask));
            let ay = _mm512_castsi512_pd(_mm512_and_epi64(_mm512_castpd_si512(y), abs_mask));
            let large = _mm512_max_pd(ax, ay);
            let small = _mm512_min_pd(ax, ay);
            let r = _mm512_div_pd(small, large);
            let rad = _mm512_sqrt_pd(_mm512_add_pd(one, _mm512_mul_pd(r, r)));
            let eq = _mm512_cmp_pd_mask::<_CMP_EQ_OQ>(small, large);
            let d = _mm512_mul_pd(large, _mm512_mask_blend_pd(eq, rad, sqrt2));
            let scale = _mm512_div_pd(_mm512_loadu_pd(pl.add(i)), d);
            let s = _mm512_loadu_pd(ps.add(i));
            let fx = _mm512_mul_pd(_mm512_sub_pd(x, _mm512_mul_pd(x, scale)), s);
            let fy = _mm512_mul_pd(_mm512_sub_pd(y, _mm512_mul_pd(y, scale)), s);
            _mm512_storeu_pd(pd.add(i), d);
            _mm512_storeu_pd(pfx.add(i), fx);
            _mm512_storeu_pd(pfy.add(i), fy);
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn interact_chunk_16(
        i: usize,
        vcx: __m512d,
        vcy: __m512d,
        one: __m512d,
        sqrt2: __m512d,
        abs_mask: __m512i,
        px: *const f64,
        py: *const f64,
        pl: *const f64,
        ps: *const f64,
        pd: *mut f64,
        pfx: *mut f64,
        pfy: *mut f64,
    ) {
        unsafe {
            let x0 = _mm512_sub_pd(vcx, _mm512_loadu_pd(px.add(i)));
            let y0 = _mm512_sub_pd(vcy, _mm512_loadu_pd(py.add(i)));
            let x1 = _mm512_sub_pd(vcx, _mm512_loadu_pd(px.add(i + 8)));
            let y1 = _mm512_sub_pd(vcy, _mm512_loadu_pd(py.add(i + 8)));

            let ax0 = _mm512_castsi512_pd(_mm512_and_epi64(_mm512_castpd_si512(x0), abs_mask));
            let ay0 = _mm512_castsi512_pd(_mm512_and_epi64(_mm512_castpd_si512(y0), abs_mask));
            let ax1 = _mm512_castsi512_pd(_mm512_and_epi64(_mm512_castpd_si512(x1), abs_mask));
            let ay1 = _mm512_castsi512_pd(_mm512_and_epi64(_mm512_castpd_si512(y1), abs_mask));

            let large0 = _mm512_max_pd(ax0, ay0);
            let small0 = _mm512_min_pd(ax0, ay0);
            let large1 = _mm512_max_pd(ax1, ay1);
            let small1 = _mm512_min_pd(ax1, ay1);

            let r0 = _mm512_div_pd(small0, large0);
            let r1 = _mm512_div_pd(small1, large1);
            let rad0 = _mm512_sqrt_pd(_mm512_add_pd(one, _mm512_mul_pd(r0, r0)));
            let rad1 = _mm512_sqrt_pd(_mm512_add_pd(one, _mm512_mul_pd(r1, r1)));
            let eq0 = _mm512_cmp_pd_mask::<_CMP_EQ_OQ>(small0, large0);
            let eq1 = _mm512_cmp_pd_mask::<_CMP_EQ_OQ>(small1, large1);
            let d0 = _mm512_mul_pd(large0, _mm512_mask_blend_pd(eq0, rad0, sqrt2));
            let d1 = _mm512_mul_pd(large1, _mm512_mask_blend_pd(eq1, rad1, sqrt2));

            let scale0 = _mm512_div_pd(_mm512_loadu_pd(pl.add(i)), d0);
            let scale1 = _mm512_div_pd(_mm512_loadu_pd(pl.add(i + 8)), d1);

            let s0 = _mm512_loadu_pd(ps.add(i));
            let fx0 = _mm512_mul_pd(_mm512_sub_pd(x0, _mm512_mul_pd(x0, scale0)), s0);
            let fy0 = _mm512_mul_pd(_mm512_sub_pd(y0, _mm512_mul_pd(y0, scale0)), s0);
            _mm512_storeu_pd(pd.add(i), d0);
            _mm512_storeu_pd(pfx.add(i), fx0);
            _mm512_storeu_pd(pfy.add(i), fy0);

            let s1 = _mm512_loadu_pd(ps.add(i + 8));
            let fx1 = _mm512_mul_pd(_mm512_sub_pd(x1, _mm512_mul_pd(x1, scale1)), s1);
            let fy1 = _mm512_mul_pd(_mm512_sub_pd(y1, _mm512_mul_pd(y1, scale1)), s1);
            _mm512_storeu_pd(pd.add(i + 8), d1);
            _mm512_storeu_pd(pfx.add(i + 8), fx1);
            _mm512_storeu_pd(pfy.add(i + 8), fy1);
        }
    }

    // Use only AVX-512F + AVX2 extracts (avoiding AVX-512DQ `_mm512_extractf64x2_pd`).
    #[inline(always)]
    unsafe fn fold_interleaved_4(mut acc: __m128d, f: __m512d) -> __m128d {
        unsafe {
            let lo = _mm512_castpd512_pd256(f);
            let hi = _mm512_extractf64x4_pd::<1>(f);
            acc = _mm_add_pd(acc, _mm256_castpd256_pd128(lo));
            acc = _mm_add_pd(acc, _mm256_extractf128_pd::<1>(lo));
            acc = _mm_add_pd(acc, _mm256_castpd256_pd128(hi));
            _mm_add_pd(acc, _mm256_extractf128_pd::<1>(hi))
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn accum_hessian_8(
        acc: __m256d,
        vcx: __m512d,
        vcy: __m512d,
        one: __m512d,
        sq: __m512d,
        ic: __m512d,
        px: *const f64,
        py: *const f64,
        pl: *const f64,
        ps: *const f64,
        pls: *const f64,
    ) -> __m256d {
        unsafe {
            let x = _mm512_sub_pd(vcx, _mm512_loadu_pd(px));
            let y = _mm512_sub_pd(vcy, _mm512_loadu_pd(py));
            let l = _mm512_loadu_pd(pl);
            let s = _mm512_loadu_pd(ps);
            let ls = _mm512_loadu_pd(pls);
            let xx = _mm512_mul_pd(
                s,
                _mm512_add_pd(
                    one,
                    _mm512_mul_pd(_mm512_mul_pd(l, _mm512_sub_pd(_mm512_mul_pd(x, x), sq)), ic),
                ),
            );
            let xy = _mm512_mul_pd(_mm512_mul_pd(_mm512_mul_pd(ls, x), y), ic);
            let yx = _mm512_mul_pd(_mm512_mul_pd(_mm512_mul_pd(ls, y), x), ic);
            let yy = _mm512_mul_pd(
                s,
                _mm512_add_pd(
                    one,
                    _mm512_mul_pd(_mm512_mul_pd(l, _mm512_sub_pd(_mm512_mul_pd(y, y), sq)), ic),
                ),
            );
            fold_8x4(acc, xx, xy, yx, yy)
        }
    }

    impl Kernel for Avx512 {
        #[inline]
        #[target_feature(enable = "avx512f")]
        unsafe fn sum_pass_gradients(count: usize, pair_f: &[[f64; 2]], grad: &mut [[f64; 2]]) {
            unsafe {
                grad.fill([0.0, 0.0]);
                let pf = pair_f.as_ptr() as *const f64;
                let pg = grad.as_mut_ptr() as *mut f64;

                let mut i = 1;
                while i + 4 <= count {
                    let r0 = i * (i - 1);
                    let r1 = (i + 1) * i;
                    let r2 = (i + 2) * (i + 1);
                    let r3 = (i + 3) * (i + 2);
                    let mut a0 = _mm_setzero_pd();
                    let mut a1 = _mm_setzero_pd();
                    let mut a2 = _mm_setzero_pd();
                    let mut a3 = _mm_setzero_pd();
                    let mut j = 0;
                    while j + 4 <= i {
                        let jj = 2 * j;
                        let f0 = _mm512_loadu_pd(pf.add(r0 + jj));
                        let f1 = _mm512_loadu_pd(pf.add(r1 + jj));
                        let f2 = _mm512_loadu_pd(pf.add(r2 + jj));
                        let f3 = _mm512_loadu_pd(pf.add(r3 + jj));
                        let mut g = _mm512_loadu_pd(pg.add(jj));
                        g = _mm512_sub_pd(g, f0);
                        g = _mm512_sub_pd(g, f1);
                        g = _mm512_sub_pd(g, f2);
                        g = _mm512_sub_pd(g, f3);
                        _mm512_storeu_pd(pg.add(jj), g);
                        a0 = fold_interleaved_4(a0, f0);
                        a1 = fold_interleaved_4(a1, f1);
                        a2 = fold_interleaved_4(a2, f2);
                        a3 = fold_interleaved_4(a3, f3);
                        j += 4;
                    }
                    while j < i {
                        let jj = 2 * j;
                        let f0 = _mm_loadu_pd(pf.add(r0 + jj));
                        let f1 = _mm_loadu_pd(pf.add(r1 + jj));
                        let f2 = _mm_loadu_pd(pf.add(r2 + jj));
                        let f3 = _mm_loadu_pd(pf.add(r3 + jj));
                        let mut g = _mm_loadu_pd(pg.add(jj));
                        g = _mm_sub_pd(g, f0);
                        g = _mm_sub_pd(g, f1);
                        g = _mm_sub_pd(g, f2);
                        g = _mm_sub_pd(g, f3);
                        _mm_storeu_pd(pg.add(jj), g);
                        a0 = _mm_add_pd(a0, f0);
                        a1 = _mm_add_pd(a1, f1);
                        a2 = _mm_add_pd(a2, f2);
                        a3 = _mm_add_pd(a3, f3);
                        j += 1;
                    }
                    finish_corner_4(pf, pg, i, r1, r2, r3, a0, a1, a2, a3);
                    i += 4;
                }
                while i < count {
                    let r = i * (i - 1);
                    let mut a = _mm_setzero_pd();
                    let mut j = 0;
                    while j + 4 <= i {
                        let jj = 2 * j;
                        let f = _mm512_loadu_pd(pf.add(r + jj));
                        let g = _mm512_loadu_pd(pg.add(jj));
                        _mm512_storeu_pd(pg.add(jj), _mm512_sub_pd(g, f));
                        a = fold_interleaved_4(a, f);
                        j += 4;
                    }
                    while j < i {
                        let jj = 2 * j;
                        let f = _mm_loadu_pd(pf.add(r + jj));
                        let g = _mm_loadu_pd(pg.add(jj));
                        _mm_storeu_pd(pg.add(jj), _mm_sub_pd(g, f));
                        a = _mm_add_pd(a, f);
                        j += 1;
                    }
                    _mm_storeu_pd(pg.add(2 * i), a);
                    i += 1;
                }
            }
        }

        #[inline]
        #[target_feature(enable = "avx512f")]
        unsafe fn largest_gradient(
            grad: &[[f64; 2]],
            mut best_site: usize,
            mut best_energy: f64,
        ) -> (usize, f64) {
            unsafe {
                let n = grad.len();
                let pg = grad.as_ptr() as *const f64;

                let mut vmax = _mm512_setzero_pd();
                let mut i = 0;
                while i + 8 <= n {
                    let v0 = _mm512_loadu_pd(pg.add(2 * i));
                    let v1 = _mm512_loadu_pd(pg.add(2 * i + 8));
                    let s0 = _mm512_mul_pd(v0, v0);
                    let s1 = _mm512_mul_pd(v1, v1);
                    let sq = _mm512_add_pd(_mm512_unpacklo_pd(s0, s1), _mm512_unpackhi_pd(s0, s1));
                    vmax = _mm512_max_pd(vmax, sq);
                    i += 8;
                }
                let mut lane_max = [0.0_f64; 8];
                _mm512_storeu_pd(lane_max.as_mut_ptr(), vmax);
                let mut max_sq = best_energy * best_energy;
                for &v in &lane_max {
                    if v > max_sq || v.is_nan() {
                        max_sq = v;
                    }
                }
                while i < n {
                    let g = *grad.get_unchecked(i);
                    let sq = g[0] * g[0] + g[1] * g[1];
                    if sq > max_sq || sq.is_nan() {
                        max_sq = sq;
                    }
                    i += 1;
                }

                let thresh = if max_sq > 1e-290 && max_sq.is_finite() {
                    max_sq * (1.0 - 1e-12)
                } else {
                    0.0
                };
                let vthresh = _mm512_set1_pd(thresh);
                i = 0;
                while i + 8 <= n {
                    let v0 = _mm512_loadu_pd(pg.add(2 * i));
                    let v1 = _mm512_loadu_pd(pg.add(2 * i + 8));
                    let s0 = _mm512_mul_pd(v0, v0);
                    let s1 = _mm512_mul_pd(v1, v1);
                    let sq = _mm512_add_pd(_mm512_unpacklo_pd(s0, s1), _mm512_unpackhi_pd(s0, s1));
                    if _mm512_cmp_pd_mask::<_CMP_NLT_UQ>(sq, vthresh) != 0 {
                        for k in 0..8 {
                            let idx = i + k;
                            check_gradient_candidate(
                                idx,
                                *grad.get_unchecked(idx),
                                thresh,
                                &mut best_site,
                                &mut best_energy,
                            );
                        }
                    }
                    i += 8;
                }
                while i < n {
                    check_gradient_candidate(
                        i,
                        *grad.get_unchecked(i),
                        thresh,
                        &mut best_site,
                        &mut best_energy,
                    );
                    i += 1;
                }
                (best_site, best_energy)
            }
        }

        #[inline]
        #[target_feature(enable = "avx512f")]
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
        ) {
            unsafe {
                let n = pos_x.len();
                let vcx = _mm512_set1_pd(*cx);
                let vcy = _mm512_set1_pd(*cy);
                let one = _mm512_set1_pd(1.0);
                let mut acc = _mm256_setzero_pd();

                let px = pos_x.as_ptr();
                let py = pos_y.as_ptr();
                let pd = row_dist.as_ptr();
                let pl = lengths.as_ptr();
                let ps = strengths.as_ptr();
                let pls = len_strs.as_ptr();

                let mut i = 0;
                while i + 16 <= n {
                    let d0 = _mm512_loadu_pd(pd.add(i));
                    let d1 = _mm512_loadu_pd(pd.add(i + 8));
                    let sq0 = _mm512_mul_pd(d0, d0);
                    let sq1 = _mm512_mul_pd(d1, d1);
                    let ic0 = _mm512_div_pd(one, _mm512_mul_pd(sq0, d0));
                    let ic1 = _mm512_div_pd(one, _mm512_mul_pd(sq1, d1));
                    acc = accum_hessian_8(
                        acc,
                        vcx,
                        vcy,
                        one,
                        sq0,
                        ic0,
                        px.add(i),
                        py.add(i),
                        pl.add(i),
                        ps.add(i),
                        pls.add(i),
                    );
                    acc = accum_hessian_8(
                        acc,
                        vcx,
                        vcy,
                        one,
                        sq1,
                        ic1,
                        px.add(i + 8),
                        py.add(i + 8),
                        pl.add(i + 8),
                        ps.add(i + 8),
                        pls.add(i + 8),
                    );
                    i += 16;
                }
                if i < n {
                    let d0 = _mm512_loadu_pd(pd.add(i));
                    let sq0 = _mm512_mul_pd(d0, d0);
                    let ic0 = _mm512_div_pd(one, _mm512_mul_pd(sq0, d0));
                    acc = accum_hessian_8(
                        acc,
                        vcx,
                        vcy,
                        one,
                        sq0,
                        ic0,
                        px.add(i),
                        py.add(i),
                        pl.add(i),
                        ps.add(i),
                        pls.add(i),
                    );
                }

                let mut out = [0.0_f64; 4];
                _mm256_storeu_pd(out.as_mut_ptr(), acc);
                let [xx, xy, yx, yy] = out;
                let determinant = xx * yy - yx * xy;
                *cx -= (gx * yy - gy * xy) / determinant;
                *cy -= (xx * gy - yx * gx) / determinant;
            }
        }

        #[inline]
        #[target_feature(enable = "avx512f")]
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
        ) -> (f64, f64) {
            unsafe {
                let n = pos_x.len();
                debug_assert_eq!(n % 8, 0);
                mask_site_and_tail(count, site, cx, cy, pos_x, pos_y);

                let vcx = _mm512_set1_pd(cx);
                let vcy = _mm512_set1_pd(cy);
                let one = _mm512_set1_pd(1.0);
                let sqrt2 = _mm512_set1_pd(std::f64::consts::SQRT_2);
                let abs_mask = _mm512_set1_epi64(0x7fff_ffff_ffff_ffff);

                let px = pos_x.as_ptr();
                let py = pos_y.as_ptr();
                let pl = lengths.as_ptr();
                let ps = strengths.as_ptr();
                let pd = row_dist.as_mut_ptr();
                let pfx = row_fx.as_mut_ptr();
                let pfy = row_fy.as_mut_ptr();

                // Software-pipeline 48 lanes ahead so the serial `gx`/`gy` scalar sums read
                // already-written L1 values without waiting on the in-flight div/sqrt chain.
                const LOOKAHEAD: usize = 48;
                let mut prod = 0;
                while prod < LOOKAHEAD && prod + 16 <= n {
                    interact_chunk_16(
                        prod, vcx, vcy, one, sqrt2, abs_mask, px, py, pl, ps, pd, pfx, pfy,
                    );
                    prod += 16;
                }
                let mut cons = 0;
                let mut gx = 0.0_f64;
                let mut gy = 0.0_f64;
                while prod + 16 <= n {
                    interact_chunk_16(
                        prod, vcx, vcy, one, sqrt2, abs_mask, px, py, pl, ps, pd, pfx, pfy,
                    );
                    (gx, gy) = accum_grad_8(gx, gy, pfx, pfy, cons);
                    (gx, gy) = accum_grad_8(gx, gy, pfx, pfy, cons + 8);
                    prod += 16;
                    cons += 16;
                }
                if prod < n {
                    interact_chunk_8(
                        prod, vcx, vcy, one, sqrt2, abs_mask, px, py, pl, ps, pd, pfx, pfy,
                    );
                }
                while cons + 8 <= n {
                    (gx, gy) = accum_grad_8(gx, gy, pfx, pfy, cons);
                    cons += 8;
                }
                (gx, gy)
            }
        }

        #[inline]
        #[target_feature(enable = "avx512f")]
        unsafe fn scatter_row_prefix(
            site: usize,
            pair_row: &mut [[f64; 2]],
            grad: &mut [[f64; 2]],
            row_fx: &[f64],
            row_fy: &[f64],
        ) {
            unsafe {
                let pf = pair_row.as_mut_ptr() as *mut f64;
                let pg = grad.as_mut_ptr() as *mut f64;
                let rfx = row_fx.as_ptr();
                let rfy = row_fy.as_ptr();
                let idx0 = _mm512_setr_epi64(0, 8, 1, 9, 2, 10, 3, 11);
                let idx1 = _mm512_setr_epi64(4, 12, 5, 13, 6, 14, 7, 15);
                let mut j = 0;
                while j + 8 <= site {
                    let fx = _mm512_loadu_pd(rfx.add(j));
                    let fy = _mm512_loadu_pd(rfy.add(j));
                    let new0 = _mm512_permutex2var_pd(fx, idx0, fy);
                    let new1 = _mm512_permutex2var_pd(fx, idx1, fy);
                    let jj = 2 * j;
                    let old0 = _mm512_loadu_pd(pf.add(jj));
                    let old1 = _mm512_loadu_pd(pf.add(jj + 8));
                    _mm512_storeu_pd(pf.add(jj), new0);
                    _mm512_storeu_pd(pf.add(jj + 8), new1);
                    let g0 = _mm512_loadu_pd(pg.add(jj));
                    let g1 = _mm512_loadu_pd(pg.add(jj + 8));
                    _mm512_storeu_pd(pg.add(jj), _mm512_add_pd(g0, _mm512_sub_pd(old0, new0)));
                    _mm512_storeu_pd(pg.add(jj + 8), _mm512_add_pd(g1, _mm512_sub_pd(old1, new1)));
                    j += 8;
                }
                while j < site {
                    let jj = 2 * j;
                    let new_f = _mm_set_pd(*rfy.add(j), *rfx.add(j));
                    let old_f = _mm_loadu_pd(pf.add(jj));
                    _mm_storeu_pd(pf.add(jj), new_f);
                    let g = _mm_loadu_pd(pg.add(jj));
                    _mm_storeu_pd(pg.add(jj), _mm_add_pd(g, _mm_sub_pd(old_f, new_f)));
                    j += 1;
                }
            }
        }
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn solve_avx512(
        positions: &mut [Point],
        springs: &SpringMatrix,
        passes: usize,
    ) {
        unsafe { solve_loop::<Avx512>(positions, springs, passes) }
    }
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::x86_common::{accum_grad_8, finish_corner_4, fold_4x4};
    use super::*;
    use std::arch::x86_64::*;

    struct Avx2;

    #[inline(always)]
    unsafe fn fold_interleaved_2(mut acc: __m128d, f: __m256d) -> __m128d {
        unsafe {
            acc = _mm_add_pd(acc, _mm256_castpd256_pd128(f));
            _mm_add_pd(acc, _mm256_extractf128_pd::<1>(f))
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn accum_hessian_4(
        acc: __m256d,
        vcx: __m256d,
        vcy: __m256d,
        one: __m256d,
        sq: __m256d,
        ic: __m256d,
        px: *const f64,
        py: *const f64,
        pl: *const f64,
        ps: *const f64,
        pls: *const f64,
    ) -> __m256d {
        unsafe {
            let x = _mm256_sub_pd(vcx, _mm256_loadu_pd(px));
            let y = _mm256_sub_pd(vcy, _mm256_loadu_pd(py));
            let l = _mm256_loadu_pd(pl);
            let s = _mm256_loadu_pd(ps);
            let ls = _mm256_loadu_pd(pls);
            let xx = _mm256_mul_pd(
                s,
                _mm256_add_pd(
                    one,
                    _mm256_mul_pd(_mm256_mul_pd(l, _mm256_sub_pd(_mm256_mul_pd(x, x), sq)), ic),
                ),
            );
            let xy = _mm256_mul_pd(_mm256_mul_pd(_mm256_mul_pd(ls, x), y), ic);
            let yx = _mm256_mul_pd(_mm256_mul_pd(_mm256_mul_pd(ls, y), x), ic);
            let yy = _mm256_mul_pd(
                s,
                _mm256_add_pd(
                    one,
                    _mm256_mul_pd(_mm256_mul_pd(l, _mm256_sub_pd(_mm256_mul_pd(y, y), sq)), ic),
                ),
            );
            fold_4x4(acc, xx, xy, yx, yy)
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn interact_chunk_8(
        i: usize,
        vcx: __m256d,
        vcy: __m256d,
        one: __m256d,
        sqrt2: __m256d,
        abs_mask: __m256d,
        px: *const f64,
        py: *const f64,
        pl: *const f64,
        ps: *const f64,
        pd: *mut f64,
        pfx: *mut f64,
        pfy: *mut f64,
    ) {
        unsafe {
            let x0 = _mm256_sub_pd(vcx, _mm256_loadu_pd(px.add(i)));
            let y0 = _mm256_sub_pd(vcy, _mm256_loadu_pd(py.add(i)));
            let x1 = _mm256_sub_pd(vcx, _mm256_loadu_pd(px.add(i + 4)));
            let y1 = _mm256_sub_pd(vcy, _mm256_loadu_pd(py.add(i + 4)));

            let ax0 = _mm256_and_pd(x0, abs_mask);
            let ay0 = _mm256_and_pd(y0, abs_mask);
            let ax1 = _mm256_and_pd(x1, abs_mask);
            let ay1 = _mm256_and_pd(y1, abs_mask);

            let large0 = _mm256_max_pd(ax0, ay0);
            let small0 = _mm256_min_pd(ax0, ay0);
            let large1 = _mm256_max_pd(ax1, ay1);
            let small1 = _mm256_min_pd(ax1, ay1);

            let r0 = _mm256_div_pd(small0, large0);
            let r1 = _mm256_div_pd(small1, large1);
            let rad0 = _mm256_sqrt_pd(_mm256_add_pd(one, _mm256_mul_pd(r0, r0)));
            let rad1 = _mm256_sqrt_pd(_mm256_add_pd(one, _mm256_mul_pd(r1, r1)));
            let eq0 = _mm256_cmp_pd::<_CMP_EQ_OQ>(small0, large0);
            let eq1 = _mm256_cmp_pd::<_CMP_EQ_OQ>(small1, large1);
            let d0 = _mm256_mul_pd(large0, _mm256_blendv_pd(rad0, sqrt2, eq0));
            let d1 = _mm256_mul_pd(large1, _mm256_blendv_pd(rad1, sqrt2, eq1));

            let scale0 = _mm256_div_pd(_mm256_loadu_pd(pl.add(i)), d0);
            let scale1 = _mm256_div_pd(_mm256_loadu_pd(pl.add(i + 4)), d1);

            let s0 = _mm256_loadu_pd(ps.add(i));
            let fx0 = _mm256_mul_pd(_mm256_sub_pd(x0, _mm256_mul_pd(x0, scale0)), s0);
            let fy0 = _mm256_mul_pd(_mm256_sub_pd(y0, _mm256_mul_pd(y0, scale0)), s0);
            _mm256_storeu_pd(pd.add(i), d0);
            _mm256_storeu_pd(pfx.add(i), fx0);
            _mm256_storeu_pd(pfy.add(i), fy0);

            let s1 = _mm256_loadu_pd(ps.add(i + 4));
            let fx1 = _mm256_mul_pd(_mm256_sub_pd(x1, _mm256_mul_pd(x1, scale1)), s1);
            let fy1 = _mm256_mul_pd(_mm256_sub_pd(y1, _mm256_mul_pd(y1, scale1)), s1);
            _mm256_storeu_pd(pd.add(i + 4), d1);
            _mm256_storeu_pd(pfx.add(i + 4), fx1);
            _mm256_storeu_pd(pfy.add(i + 4), fy1);
        }
    }

    impl Kernel for Avx2 {
        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn sum_pass_gradients(count: usize, pair_f: &[[f64; 2]], grad: &mut [[f64; 2]]) {
            unsafe {
                grad.fill([0.0, 0.0]);
                let pf = pair_f.as_ptr() as *const f64;
                let pg = grad.as_mut_ptr() as *mut f64;

                let mut i = 1;
                while i + 4 <= count {
                    let r0 = i * (i - 1);
                    let r1 = (i + 1) * i;
                    let r2 = (i + 2) * (i + 1);
                    let r3 = (i + 3) * (i + 2);
                    let mut a0 = _mm_setzero_pd();
                    let mut a1 = _mm_setzero_pd();
                    let mut a2 = _mm_setzero_pd();
                    let mut a3 = _mm_setzero_pd();
                    let mut j = 0;
                    while j + 2 <= i {
                        let jj = 2 * j;
                        let f0 = _mm256_loadu_pd(pf.add(r0 + jj));
                        let f1 = _mm256_loadu_pd(pf.add(r1 + jj));
                        let f2 = _mm256_loadu_pd(pf.add(r2 + jj));
                        let f3 = _mm256_loadu_pd(pf.add(r3 + jj));
                        let mut g = _mm256_loadu_pd(pg.add(jj));
                        g = _mm256_sub_pd(g, f0);
                        g = _mm256_sub_pd(g, f1);
                        g = _mm256_sub_pd(g, f2);
                        g = _mm256_sub_pd(g, f3);
                        _mm256_storeu_pd(pg.add(jj), g);
                        a0 = fold_interleaved_2(a0, f0);
                        a1 = fold_interleaved_2(a1, f1);
                        a2 = fold_interleaved_2(a2, f2);
                        a3 = fold_interleaved_2(a3, f3);
                        j += 2;
                    }
                    while j < i {
                        let jj = 2 * j;
                        let f0 = _mm_loadu_pd(pf.add(r0 + jj));
                        let f1 = _mm_loadu_pd(pf.add(r1 + jj));
                        let f2 = _mm_loadu_pd(pf.add(r2 + jj));
                        let f3 = _mm_loadu_pd(pf.add(r3 + jj));
                        let mut g = _mm_loadu_pd(pg.add(jj));
                        g = _mm_sub_pd(g, f0);
                        g = _mm_sub_pd(g, f1);
                        g = _mm_sub_pd(g, f2);
                        g = _mm_sub_pd(g, f3);
                        _mm_storeu_pd(pg.add(jj), g);
                        a0 = _mm_add_pd(a0, f0);
                        a1 = _mm_add_pd(a1, f1);
                        a2 = _mm_add_pd(a2, f2);
                        a3 = _mm_add_pd(a3, f3);
                        j += 1;
                    }
                    finish_corner_4(pf, pg, i, r1, r2, r3, a0, a1, a2, a3);
                    i += 4;
                }
                while i < count {
                    let r = i * (i - 1);
                    let mut a = _mm_setzero_pd();
                    let mut j = 0;
                    while j + 2 <= i {
                        let jj = 2 * j;
                        let f = _mm256_loadu_pd(pf.add(r + jj));
                        let g = _mm256_loadu_pd(pg.add(jj));
                        _mm256_storeu_pd(pg.add(jj), _mm256_sub_pd(g, f));
                        a = fold_interleaved_2(a, f);
                        j += 2;
                    }
                    while j < i {
                        let jj = 2 * j;
                        let f = _mm_loadu_pd(pf.add(r + jj));
                        let g = _mm_loadu_pd(pg.add(jj));
                        _mm_storeu_pd(pg.add(jj), _mm_sub_pd(g, f));
                        a = _mm_add_pd(a, f);
                        j += 1;
                    }
                    _mm_storeu_pd(pg.add(2 * i), a);
                    i += 1;
                }
            }
        }

        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn largest_gradient(
            grad: &[[f64; 2]],
            mut best_site: usize,
            mut best_energy: f64,
        ) -> (usize, f64) {
            unsafe {
                let n = grad.len();
                let pg = grad.as_ptr() as *const f64;

                let mut vmax = _mm256_setzero_pd();
                let mut i = 0;
                while i + 4 <= n {
                    let v0 = _mm256_loadu_pd(pg.add(2 * i));
                    let v1 = _mm256_loadu_pd(pg.add(2 * i + 4));
                    let s0 = _mm256_mul_pd(v0, v0);
                    let s1 = _mm256_mul_pd(v1, v1);
                    let sq = _mm256_add_pd(_mm256_unpacklo_pd(s0, s1), _mm256_unpackhi_pd(s0, s1));
                    vmax = _mm256_max_pd(vmax, sq);
                    i += 4;
                }
                let mut lane_max = [0.0_f64; 4];
                _mm256_storeu_pd(lane_max.as_mut_ptr(), vmax);
                let mut max_sq = best_energy * best_energy;
                for &v in &lane_max {
                    if v > max_sq || v.is_nan() {
                        max_sq = v;
                    }
                }
                while i < n {
                    let g = *grad.get_unchecked(i);
                    let sq = g[0] * g[0] + g[1] * g[1];
                    if sq > max_sq || sq.is_nan() {
                        max_sq = sq;
                    }
                    i += 1;
                }

                let thresh = if max_sq > 1e-290 && max_sq.is_finite() {
                    max_sq * (1.0 - 1e-12)
                } else {
                    0.0
                };
                let vthresh = _mm256_set1_pd(thresh);
                i = 0;
                while i + 4 <= n {
                    let v0 = _mm256_loadu_pd(pg.add(2 * i));
                    let v1 = _mm256_loadu_pd(pg.add(2 * i + 4));
                    let s0 = _mm256_mul_pd(v0, v0);
                    let s1 = _mm256_mul_pd(v1, v1);
                    let sq = _mm256_add_pd(_mm256_unpacklo_pd(s0, s1), _mm256_unpackhi_pd(s0, s1));
                    let mask = _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_NLT_UQ>(sq, vthresh));
                    if mask != 0 {
                        for k in 0..4 {
                            let idx = i + k;
                            check_gradient_candidate(
                                idx,
                                *grad.get_unchecked(idx),
                                thresh,
                                &mut best_site,
                                &mut best_energy,
                            );
                        }
                    }
                    i += 4;
                }
                while i < n {
                    check_gradient_candidate(
                        i,
                        *grad.get_unchecked(i),
                        thresh,
                        &mut best_site,
                        &mut best_energy,
                    );
                    i += 1;
                }
                (best_site, best_energy)
            }
        }

        #[inline]
        #[target_feature(enable = "avx2")]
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
        ) {
            unsafe {
                let n = pos_x.len();
                let vcx = _mm256_set1_pd(*cx);
                let vcy = _mm256_set1_pd(*cy);
                let one = _mm256_set1_pd(1.0);
                let mut acc = _mm256_setzero_pd();

                let px = pos_x.as_ptr();
                let py = pos_y.as_ptr();
                let pd = row_dist.as_ptr();
                let pl = lengths.as_ptr();
                let ps = strengths.as_ptr();
                let pls = len_strs.as_ptr();

                let mut i = 0;
                while i + 8 <= n {
                    let d0 = _mm256_loadu_pd(pd.add(i));
                    let d1 = _mm256_loadu_pd(pd.add(i + 4));
                    let sq0 = _mm256_mul_pd(d0, d0);
                    let sq1 = _mm256_mul_pd(d1, d1);
                    let ic0 = _mm256_div_pd(one, _mm256_mul_pd(sq0, d0));
                    let ic1 = _mm256_div_pd(one, _mm256_mul_pd(sq1, d1));
                    acc = accum_hessian_4(
                        acc,
                        vcx,
                        vcy,
                        one,
                        sq0,
                        ic0,
                        px.add(i),
                        py.add(i),
                        pl.add(i),
                        ps.add(i),
                        pls.add(i),
                    );
                    acc = accum_hessian_4(
                        acc,
                        vcx,
                        vcy,
                        one,
                        sq1,
                        ic1,
                        px.add(i + 4),
                        py.add(i + 4),
                        pl.add(i + 4),
                        ps.add(i + 4),
                        pls.add(i + 4),
                    );
                    i += 8;
                }
                let mut out = [0.0_f64; 4];
                _mm256_storeu_pd(out.as_mut_ptr(), acc);
                let [xx, xy, yx, yy] = out;
                let determinant = xx * yy - yx * xy;
                *cx -= (gx * yy - gy * xy) / determinant;
                *cy -= (xx * gy - yx * gx) / determinant;
            }
        }

        #[inline]
        #[target_feature(enable = "avx2")]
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
        ) -> (f64, f64) {
            unsafe {
                let n = pos_x.len();
                debug_assert_eq!(n % 8, 0);
                mask_site_and_tail(count, site, cx, cy, pos_x, pos_y);

                let vcx = _mm256_set1_pd(cx);
                let vcy = _mm256_set1_pd(cy);
                let one = _mm256_set1_pd(1.0);
                let sqrt2 = _mm256_set1_pd(std::f64::consts::SQRT_2);
                let abs_mask = _mm256_castsi256_pd(_mm256_set1_epi64x(0x7fff_ffff_ffff_ffff));

                let px = pos_x.as_ptr();
                let py = pos_y.as_ptr();
                let pl = lengths.as_ptr();
                let ps = strengths.as_ptr();
                let pd = row_dist.as_mut_ptr();
                let pfx = row_fx.as_mut_ptr();
                let pfy = row_fy.as_mut_ptr();

                // Software-pipeline 32 lanes ahead so the serial `gx`/`gy` scalar sums read
                // already-written L1 values without waiting on the in-flight div/sqrt chain.
                const LOOKAHEAD: usize = 32;
                let mut prod = 0;
                while prod < LOOKAHEAD && prod + 8 <= n {
                    interact_chunk_8(
                        prod, vcx, vcy, one, sqrt2, abs_mask, px, py, pl, ps, pd, pfx, pfy,
                    );
                    prod += 8;
                }
                let mut cons = 0;
                let mut gx = 0.0_f64;
                let mut gy = 0.0_f64;
                while prod + 8 <= n {
                    interact_chunk_8(
                        prod, vcx, vcy, one, sqrt2, abs_mask, px, py, pl, ps, pd, pfx, pfy,
                    );
                    (gx, gy) = accum_grad_8(gx, gy, pfx, pfy, cons);
                    prod += 8;
                    cons += 8;
                }
                while cons + 8 <= n {
                    (gx, gy) = accum_grad_8(gx, gy, pfx, pfy, cons);
                    cons += 8;
                }
                (gx, gy)
            }
        }

        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn scatter_row_prefix(
            site: usize,
            pair_row: &mut [[f64; 2]],
            grad: &mut [[f64; 2]],
            row_fx: &[f64],
            row_fy: &[f64],
        ) {
            unsafe {
                let pf = pair_row.as_mut_ptr() as *mut f64;
                let pg = grad.as_mut_ptr() as *mut f64;
                let rfx = row_fx.as_ptr();
                let rfy = row_fy.as_ptr();
                let mut j = 0;
                while j + 4 <= site {
                    let fx = _mm256_loadu_pd(rfx.add(j));
                    let fy = _mm256_loadu_pd(rfy.add(j));
                    let lo = _mm256_unpacklo_pd(fx, fy);
                    let hi = _mm256_unpackhi_pd(fx, fy);
                    let new0 = _mm256_permute2f128_pd::<0x20>(lo, hi);
                    let new1 = _mm256_permute2f128_pd::<0x31>(lo, hi);
                    let jj = 2 * j;
                    let old0 = _mm256_loadu_pd(pf.add(jj));
                    let old1 = _mm256_loadu_pd(pf.add(jj + 4));
                    _mm256_storeu_pd(pf.add(jj), new0);
                    _mm256_storeu_pd(pf.add(jj + 4), new1);
                    let g0 = _mm256_loadu_pd(pg.add(jj));
                    let g1 = _mm256_loadu_pd(pg.add(jj + 4));
                    _mm256_storeu_pd(pg.add(jj), _mm256_add_pd(g0, _mm256_sub_pd(old0, new0)));
                    _mm256_storeu_pd(pg.add(jj + 4), _mm256_add_pd(g1, _mm256_sub_pd(old1, new1)));
                    j += 4;
                }
                while j < site {
                    let jj = 2 * j;
                    let new_f = _mm_set_pd(*rfy.add(j), *rfx.add(j));
                    let old_f = _mm_loadu_pd(pf.add(jj));
                    _mm_storeu_pd(pf.add(jj), new_f);
                    let g = _mm_loadu_pd(pg.add(jj));
                    _mm_storeu_pd(pg.add(jj), _mm_add_pd(g, _mm_sub_pd(old_f, new_f)));
                    j += 1;
                }
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn solve_avx2(
        positions: &mut [Point],
        springs: &SpringMatrix,
        passes: usize,
    ) {
        unsafe { solve_loop::<Avx2>(positions, springs, passes) }
    }
}

mod portable {
    use super::*;

    struct Portable;

    impl Kernel for Portable {
        #[inline]
        unsafe fn sum_pass_gradients(count: usize, pair_f: &[[f64; 2]], grad: &mut [[f64; 2]]) {
            grad.fill([0.0, 0.0]);
            let mut off = 0;
            for i in 1..count {
                let mut gx = 0.0;
                let mut gy = 0.0;
                for j in 0..i {
                    let [fx, fy] = pair_f[off + j];
                    gx += fx;
                    gy += fy;
                    grad[j][0] -= fx;
                    grad[j][1] -= fy;
                }
                grad[i] = [gx, gy];
                off += i;
            }
        }

        #[inline]
        unsafe fn largest_gradient(
            grad: &[[f64; 2]],
            mut best_site: usize,
            mut best_energy: f64,
        ) -> (usize, f64) {
            let mut best_sq = best_energy * best_energy;
            let mut thresh = best_sq * (1.0 - 1e-12);
            for (site, &[gx, gy]) in grad.iter().enumerate() {
                if gx * gx + gy * gy < thresh {
                    continue;
                }
                let length = norm_xy(gx, gy);
                if length > best_energy {
                    best_site = site;
                    best_energy = length;
                    best_sq = length * length;
                    thresh = best_sq * (1.0 - 1e-12);
                }
            }
            (best_site, best_energy)
        }

        #[inline]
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
        ) {
            let mut xx = 0.0;
            let mut xy = 0.0;
            let mut yx = 0.0;
            let mut yy = 0.0;
            for i in 0..pos_x.len() {
                let d = row_dist[i];
                let sq = d * d;
                let ic = 1.0 / (sq * d);
                let dx = *cx - pos_x[i];
                let dy = *cy - pos_y[i];
                let l = lengths[i];
                let s = strengths[i];
                let ls = len_strs[i];
                xx += s * (1.0 + l * (dx * dx - sq) * ic);
                xy += ls * dx * dy * ic;
                yx += ls * dy * dx * ic;
                yy += s * (1.0 + l * (dy * dy - sq) * ic);
            }
            let determinant = xx * yy - yx * xy;
            *cx -= (gx * yy - gy * xy) / determinant;
            *cy -= (xx * gy - yx * gx) / determinant;
        }

        #[inline]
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
        ) -> (f64, f64) {
            mask_site_and_tail(count, site, cx, cy, pos_x, pos_y);
            let mut gx = 0.0;
            let mut gy = 0.0;
            for i in 0..count {
                if i == site {
                    row_dist[i] = 1.0;
                    row_fx[i] = 0.0;
                    row_fy[i] = 0.0;
                    continue;
                }
                let dx = cx - pos_x[i];
                let dy = cy - pos_y[i];
                let d = norm_xy(dx, dy);
                let (fx, fy) = force_xy(dx, dy, d, lengths[i], strengths[i]);
                row_dist[i] = d;
                row_fx[i] = fx;
                row_fy[i] = fy;
                gx += fx;
                gy += fy;
            }
            (gx, gy)
        }

        #[inline]
        unsafe fn scatter_row_prefix(
            site: usize,
            pair_row: &mut [[f64; 2]],
            grad: &mut [[f64; 2]],
            row_fx: &[f64],
            row_fy: &[f64],
        ) {
            for j in 0..site {
                let old = pair_row[j];
                let new_f = [row_fx[j], row_fy[j]];
                pair_row[j] = new_f;
                grad[j][0] += old[0] - new_f[0];
                grad[j][1] += old[1] - new_f[1];
            }
        }
    }

    pub(super) fn solve_portable(positions: &mut [Point], springs: &SpringMatrix, passes: usize) {
        // SAFETY: Portable kernel uses only safe scalar operations.
        unsafe { solve_loop::<Portable>(positions, springs, passes) }
    }

    #[cfg(test)]
    pub(super) unsafe fn largest_gradient_portable(
        grad: &[[f64; 2]],
        best_site: usize,
        best_energy: f64,
    ) -> (usize, f64) {
        unsafe { Portable::largest_gradient(grad, best_site, best_energy) }
    }
}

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

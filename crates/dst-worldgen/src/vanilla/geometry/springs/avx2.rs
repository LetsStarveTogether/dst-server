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
pub(super) unsafe fn solve_avx2(positions: &mut [Point], springs: &SpringMatrix, passes: usize) {
    unsafe { solve_loop::<Avx2>(positions, springs, passes) }
}

use super::x86_common::{accum_grad_8, finish_corner_4, fold_4x4};
use super::*;
use std::arch::x86_64::*;

struct Avx512;

#[inline(always)]
unsafe fn fold_8x4(acc: __m256d, xx: __m512d, xy: __m512d, yx: __m512d, yy: __m512d) -> __m256d {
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
pub(super) unsafe fn solve_avx512(positions: &mut [Point], springs: &SpringMatrix, passes: usize) {
    unsafe { solve_loop::<Avx512>(positions, springs, passes) }
}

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

// Each full group starts at a multiple of four, so both vector widths cover its prefix exactly.
#[inline(always)]
pub(super) unsafe fn sum_pass_gradients<const PAIRS: usize>(
    pair_f: &[[f64; 2]],
    grad: &mut [[f64; 2]],
    mut accumulate: impl FnMut(*mut f64, [*const f64; 4], &mut [__m128d; 4]),
) {
    const { assert!(matches!(PAIRS, 2 | 4)) };
    let count = grad.len();
    debug_assert_eq!(pair_f.len(), count * count.saturating_sub(1) / 2);
    let pf = pair_f.as_ptr().cast::<f64>();
    let pg = grad.as_mut_ptr().cast::<f64>();
    unsafe {
        let mut i = 0;
        while i + 4 <= count {
            let r0 = i * i.saturating_sub(1);
            let r1 = (i + 1) * i;
            let r2 = (i + 2) * (i + 1);
            let r3 = (i + 3) * (i + 2);
            let mut sums = [_mm_setzero_pd(); 4];
            for j in (0..i).step_by(PAIRS) {
                let rows = [r0, r1, r2, r3].map(|r| pf.add(r + 2 * j));
                accumulate(pg.add(2 * j), rows, &mut sums);
            }
            finish_corner_4(pf, pg, i, r1, r2, r3, sums);
            i += 4;
        }
        for i in i..count {
            let r = i * i.saturating_sub(1);
            let mut sum = _mm_setzero_pd();
            for j in 0..i {
                let f = _mm_loadu_pd(pf.add(r + 2 * j));
                let g = _mm_loadu_pd(pg.add(2 * j));
                _mm_storeu_pd(pg.add(2 * j), _mm_sub_pd(g, f));
                sum = _mm_add_pd(sum, f);
            }
            _mm_storeu_pd(pg.add(2 * i), sum);
        }
    }
}

/// Finish the 4x4 lower-triangular corner for rows `i..i+4` in exact row/column order.
#[inline(always)]
unsafe fn finish_corner_4(
    pf: *const f64,
    pg: *mut f64,
    i: usize,
    r1: usize,
    r2: usize,
    r3: usize,
    [mut a0, mut a1, mut a2, mut a3]: [__m128d; 4],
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

#[inline(always)]
pub(super) fn threshold(best: f64, lanes: &[f64]) -> f64 {
    let mut max = best * best;
    for &sq in lanes {
        if sq > max || sq.is_nan() {
            max = sq;
        }
    }
    if max > 1e-290 && max.is_finite() {
        max * (1.0 - 1e-12)
    } else {
        0.0
    }
}

#[inline(always)]
pub(super) fn select_lanes<const LANES: u32>(
    mask: u32,
    grad: &[[f64; 2]],
    base: usize,
    site: &mut usize,
    energy: &mut f64,
) {
    // Unpack interleaves the two halves. Visit sites in order so ties keep the first.
    let mut ordered = (mask & 0x55) | ((mask & 0xaa) << (LANES - 1));
    while ordered != 0 {
        let i = base + (ordered.trailing_zeros() / 2) as usize;
        let [x, y] = grad[i];
        let norm = super::norm_xy(x, y);
        if norm > *energy {
            *site = i;
            *energy = norm;
        }
        ordered &= ordered - 1;
    }
}

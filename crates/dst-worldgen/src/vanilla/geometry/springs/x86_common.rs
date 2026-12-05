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

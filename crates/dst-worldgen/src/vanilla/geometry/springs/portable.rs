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

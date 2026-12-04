use super::super::SurfaceTerrain;
use crate::vanilla::geometry::points::invalid_tile;

/// Trace each edge of the swept road brush across tile boundaries, including both endpoint cells.
pub(super) fn paint_quad(map: &mut SurfaceTerrain, [a, b, c, d]: [[f32; 2]; 4]) {
    for (start, end) in [(a, b), (c, d), (a, c), (b, d)] {
        for_tiles(start, end, |x, y| {
            let side = map.side as i32;
            if (0..side).contains(&x) && (0..side).contains(&y) {
                let i = (y * side + x) as usize;
                map.tiledata[i] |= 0x2000;
                if invalid_tile(map.tiles[i]) {
                    map.tiles[i] = 4; // DIRT
                }
            }
        });
    }
}

fn for_tiles(start: [f32; 2], end: [f32; 2], mut visit: impl FnMut(i32, i32)) {
    let [mut x, mut y] = start.map(|v| v.floor() as i32);
    let [end_x, end_y] = end.map(|v| v.floor() as i32);
    let [dx, dy] = [end[0] - start[0], end[1] - start[1]];
    let next_boundary = |v: f32, delta: f32| {
        if delta > 0. {
            v.floor() + 1. - v
        } else if delta < 0. {
            v - v.floor()
        } else {
            f32::INFINITY
        }
    };
    let mut error = next_boundary(start[0], dx) * dy.abs() - next_boundary(start[1], dy) * dx.abs();
    let step_x = if dx > 0. { 1 } else { -1 };
    let step_y = if dy > 0. { 1 } else { -1 };
    for _ in 0..=x.abs_diff(end_x) + y.abs_diff(end_y) {
        visit(x, y);
        if error > 0. {
            error -= dx.abs();
            y += step_y;
        } else {
            error += dy.abs();
            x += step_x;
        }
    }
}

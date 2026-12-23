use super::super::SurfaceTerrain;
use crate::spatial::trace_line;
use crate::vanilla::geometry::points::invalid_tile;

/// Trace each edge of the swept road brush across tile boundaries, including both endpoint cells.
pub(super) fn paint_quad(map: &mut SurfaceTerrain, [a, b, c, d]: [[f32; 2]; 4]) {
    for (start, end) in [(a, b), (c, d), (a, c), (b, d)] {
        trace_line(start, end, |x, y| {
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

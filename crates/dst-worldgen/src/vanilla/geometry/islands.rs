//! Select the Voronoi boundaries that the dedicated server paints impassable.

use super::{SiteCell, frame::TerrainSite};

pub(super) fn room_links(sites: &[TerrainSite<'_>], links: &[[usize; 2]]) -> Vec<Vec<usize>> {
    let mut adjacent = vec![Vec::new(); sites.len()];
    for &[a, b] in links {
        if !sites[a].flags.clear_links && !sites[b].flags.clear_links {
            adjacent[a].push(b);
            adjacent[b].push(a);
        }
    }
    adjacent
}

/// Paint the boundaries between rooms.
/// The graph used for implicit links has one task parent per room.
pub(in crate::vanilla) fn separate_islands(
    size: [u32; 2],
    tiles: &mut [u16],
    tiledata: &mut [u16],
    cells: &[SiteCell<'_>],
    sites: &[TerrainSite<'_>],
    links: &[[usize; 2]],
) {
    let adjacent = room_links(sites, links);
    for (a, cell) in cells.iter().enumerate() {
        let site = &sites[a];
        if matches!(site.kind, 1 | 3) {
            continue;
        }
        for edge in &cell.edges {
            let points = &cell.vertices[edge.vertices.clone()];
            let [start, .., end] = points else { continue };
            let cut = match edge.neighbor {
                Some(b) if matches!(sites[b].kind, 1 | 3) => false,
                _ if matches!(site.kind, 5..=7) => true,
                Some(b) if matches!(sites[b].kind, 5..=7) => true,
                _ if site.flags.force_connected => false,
                None => true,
                Some(b) => !connected(
                    a,
                    b,
                    distance(start.map(|x| x as f32), end.map(|x| x as f32)),
                    sites,
                    &adjacent,
                ),
            };
            if cut {
                for segment in points.windows(2) {
                    for [dx, dy] in [[0., 0.], [1., 0.], [-1., 0.], [0., 1.], [0., -1.]] {
                        // Offset in the diagram's precision before entering the f32 line painter.
                        let shifted = |[x, y]: [f64; 2]| [(x + dx) as f32, (y + dy) as f32];
                        raster_line(size, shifted(segment[0]), shifted(segment[1]), |i| {
                            tiles[i] = 1;
                            tiledata[i] &= 0x7fff;
                        });
                    }
                }
            }
        }
    }
}

pub(super) fn distance([x, y]: [f32; 2], [other_x, other_y]: [f32; 2]) -> f32 {
    let dx = x - other_x;
    let dy = y - other_y;
    (dx * dx + dy * dy).sqrt()
}

fn connected(
    a: usize,
    b: usize,
    edge_length: f32,
    sites: &[TerrainSite<'_>],
    adjacent: &[Vec<usize>],
) -> bool {
    if distance(sites[a].position, sites[b].position) > 40.0 {
        return false;
    }
    let direct = adjacent[a].contains(&b);
    if direct && edge_length > 4.0 {
        return true;
    }
    if !direct && (sites[a].kind == 4 || sites[b].kind == 4) {
        return false;
    }
    related(a, b, sites, adjacent)
}

/// ClearNodeLinks removes explicit edges. Room parentage survives that operation.
pub(super) fn related(
    a: usize,
    b: usize,
    sites: &[TerrainSite<'_>],
    adjacent: &[Vec<usize>],
) -> bool {
    let same_parent = |i: usize, j: usize| sites[i].parent == sites[j].parent;
    same_parent(a, b)
        || adjacent[a]
            .iter()
            .any(|&i| same_parent(i, b) || adjacent[b].contains(&i))
        || adjacent[b].iter().any(|&i| same_parent(a, i))
}

/// Visit the directed, four-neighbour line used by the terrain painter.
/// Each step takes the axis with smaller accumulated error. Equal errors step in y.
pub(super) fn raster_line(
    [width, height]: [u32; 2],
    from: [f32; 2],
    to: [f32; 2],
    mut visit: impl FnMut(usize),
) {
    if width == 0 || height == 0 {
        return;
    }
    let clip = |point: [f32; 2]| {
        let bound = |value: f32, extent: u32| {
            if value >= extent as f32 {
                (extent - 1) as f32
            } else {
                value.max(0.0)
            }
        };
        [bound(point[0], width), bound(point[1], height)]
    };
    let [mut x, mut y] = clip(from);
    let [end_x, end_y] = clip(to);
    let dx = (end_x - x).abs();
    let dy = (end_y - y).abs();
    let step_x = if end_x > x { 1.0 } else { -1.0 };
    let step_y = if end_y > y { 1.0 } else { -1.0 };
    let mut error = 0.0;
    for _ in 0..(dx + dy).ceil() as usize {
        let col = (x as usize).min(width as usize - 1);
        let row = (y as usize).min(height as usize - 1);
        visit(row * width as usize + col);
        let along_x = error + dy;
        let along_y = error - dx;
        if along_x.abs() < along_y.abs() {
            x += step_x;
            error = along_x;
        } else {
            y += step_y;
            error = along_y;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vanilla::{
        geometry::{SitePosition, site_cells},
        story::TerrainFlags,
    };

    #[test]
    fn island_edge_crossing_y64_uses_the_original_vertices() {
        // Four sites around (127, 62) in 763928 seed 240731. Its lower brush stroke
        // depends on shifting the shared vertex 21649/334 before rounding to f32.
        let points = [
            ("a", 128., 57.),
            ("b", 127., 72.),
            ("c", 111., 72.),
            ("d", 139., 59.),
        ]
        .map(|(id, x, y)| SitePosition { id, x, y });
        let sites = points.each_ref().map(|point| TerrainSite {
            position: [point.x as f32, point.y as f32],
            parent: point.id,
            kind: 0,
            connection: 1,
            tile: 4,
            flags: TerrainFlags {
                clear_links: false,
                force_connected: false,
                road_poison: false,
            },
        });
        let cells = site_cells(180, &points).unwrap();
        let mut tiles = vec![4; 180 * 180];
        let mut flags = vec![u16::MAX; tiles.len()];
        separate_islands([180; 2], &mut tiles, &mut flags, &cells, &sites, &[]);
        let pixel = 62 * 180 + 127;
        assert_eq!(
            (&tiles[pixel..=pixel + 1], &flags[pixel..=pixel + 1]),
            (&[1, 4][..], &[0x7fff, 0xffff][..])
        );
    }
}

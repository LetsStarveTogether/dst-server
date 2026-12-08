//! Reopen crossings along the directed story links after island separation.

use super::{SiteCell, frame::TerrainSite, islands::raster_line, points::invalid_tile};

pub(in crate::vanilla) fn force_connectivity(
    size: [u32; 2],
    tiles: &mut [u16],
    tiledata: &mut [u16],
    sites: &[TerrainSite<'_>],
    cells: &[SiteCell<'_>],
    links: &[[usize; 2]],
) {
    let mut paint = |from: [f32; 2], to: [f32; 2], tile: u16, wide: bool| {
        // ValidateGroundTile turns a noise template into dirt and a non-land one into rock.
        let ground = match tile {
            110..=127 | 8449..=10497 => 4,
            land @ (2..=109 | 256..=8448) => land,
            _ => 3,
        };
        let offsets = [[0., 0.], [1., 0.], [0., 1.], [-1., 0.], [0., -1.]];
        for &[dx, dy] in &offsets[..if wide { 5 } else { 3 }] {
            let shift = |[x, y]: [f32; 2]| [x + dx, y + dy];
            raster_line(size, shift(from), shift(to), |i| {
                tiledata[i] &= 0x7fff;
                if invalid_tile(tiles[i]) {
                    tiles[i] = ground;
                }
            });
        }
    };
    for &[from, to] in links {
        let (source, target) = (&sites[from], &sites[to]);
        if source.flags.clear_links
            || target.flags.clear_links
            || matches!(source.kind, 1 | 7)
            || target.kind == 1
        {
            continue;
        }
        let wide = target.kind != 7
            && (source.flags.force_connected || target.flags.force_connected)
            && (source.flags.road_poison || target.flags.road_poison);
        paint(source.position, target.position, source.tile, wide);
    }

    // Room and BackgroundRoom each make a second pass across their shared cell edges.
    // Both halves use the ground of the original directed link's source.
    let anchor = |i: usize| {
        if sites[i].connection == 1 {
            sites[i].position
        } else {
            cells[i].centroid
        }
    };
    for kind in [5, 6] {
        for &[from, to] in links {
            let (source, target) = (&sites[from], &sites[to]);
            if (source.kind != kind && target.kind != kind)
                || source.flags.clear_links
                || target.flags.clear_links
                || matches!(source.kind, 1 | 3)
                || matches!(target.kind, 1 | 3)
                || !cells[from]
                    .edges
                    .iter()
                    .any(|edge| edge.neighbor == Some(to))
            {
                continue;
            }
            let (a, b) = (anchor(from), anchor(to));
            let middle = std::array::from_fn(|axis| (a[axis] + b[axis]) * 0.5);
            paint(a, middle, source.tile, false);
            paint(b, middle, source.tile, false);
        }
    }
}

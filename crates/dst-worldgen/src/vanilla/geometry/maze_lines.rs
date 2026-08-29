//! Passages drawn between cave rooms and across the archive entrance.

use super::{frame::TerrainSite, islands::raster_line, points::invalid_tile};
use crate::vanilla::SurfaceTerrain;

/// DrawCellLine with EdgeSite connects the sites in their directed edge order.
pub(in crate::vanilla) fn cell_line(
    map: &mut SurfaceTerrain,
    sites: &[TerrainSite<'_>],
    edge: [usize; 2],
    tile: u16,
    bridge: bool,
) {
    paint(map, edge.map(|i| sites[i].position), tile, bridge, 0);
}

/// The archive fills gaps at the entrance and sets bit 15 along the whole path.
pub(in crate::vanilla) fn ground_line(
    map: &mut SurfaceTerrain,
    from: [f32; 2],
    to: [f32; 2],
    tile: u16,
) {
    paint(map, [from, to], tile, true, 0x8000);
}

fn paint(
    map: &mut SurfaceTerrain,
    [from, to]: [[f32; 2]; 2],
    tile: u16,
    only_invalid: bool,
    line_flag: u16,
) {
    raster_line([map.side; 2], from, to, |i| {
        if !only_invalid || invalid_tile(map.tiles[i]) {
            map.tiles[i] = tile;
        }
        map.tiledata[i] = (map.tiledata[i] & 0x7fff) | line_flag;
    });
}

use super::{
    SiteCell, SitePosition,
    raster::{SiteTiles, visit_site_tiles},
};

/// Measure SaveEncode's rooms and build the node ID grid before ocean layouts add nodes.
pub(in crate::vanilla) fn measure_sites(
    side: u32,
    sites: &[SitePosition<'_>],
    cells: &[SiteCell<'_>],
    topology_order: &[usize],
) -> (Vec<(u32, Option<u16>)>, Vec<u16>) {
    let mut measurements = Vec::with_capacity(topology_order.len());
    let mut grid = vec![0; side as usize * side as usize];
    let mut id = 0_u16;
    for &index in topology_order {
        let cell = &cells[index];
        let position = [sites[index].x as f32, sites[index].y as f32];
        // Synthetic loop nodes have an area. CreateNodeIdTileMap skips their IDs.
        let tile_id = (!cell.id.contains("LOOP_BLANK_SUB")).then(|| {
            id += 1;
            id
        });
        let mut area = 0;
        visit_site_tiles(side, position, &cell.polygon, |at| {
            area += 1;
            if let Some(owner) = tile_id {
                grid[at] = owner;
            }
        });
        measurements.push((area, tile_id));
    }
    (measurements, grid)
}

/// Cached variant of `measure_sites` using precomputed per-site tile lists.
pub(in crate::vanilla) fn measure_sites_cached(
    side: u32,
    cells: &[SiteCell<'_>],
    site_tiles: &SiteTiles,
    topology_order: &[usize],
) -> (Vec<(u32, Option<u16>)>, Vec<u16>) {
    let mut measurements = Vec::with_capacity(topology_order.len());
    let mut grid = vec![0; side as usize * side as usize];
    let mut id = 0_u16;
    for &index in topology_order {
        let cell = &cells[index];
        let tile_id = (!cell.id.contains("LOOP_BLANK_SUB")).then(|| {
            id += 1;
            id
        });
        let cached = site_tiles.get(index);
        if let Some(owner) = tile_id {
            for &tile in cached {
                grid[tile.index as usize] = owner;
            }
        }
        measurements.push((cached.len() as u32, tile_id));
    }
    (measurements, grid)
}

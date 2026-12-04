//! The small cave rooms use WorldSim:RunCA before Lua translates its states into terrain.

use anyhow::{Result, ensure};

#[cfg(test)]
use super::raster::visit_site_tiles;
use super::{points::shuffle_native, raster::SiteTile};
use crate::vanilla::{SurfaceTerrain, WorldRng};

#[cfg(test)]
pub(in crate::vanilla) fn run_ca(
    map: &mut SurfaceTerrain,
    position: [f32; 2],
    centroid: [f32; 2],
    polygon: &[[f32; 2]],
    iterations: u8,
    random_points: Option<usize>,
    rng: &mut WorldRng,
) -> Result<()> {
    let side = map.side as usize;
    let mut site_tiles = Vec::new();
    visit_site_tiles(map.side, position, polygon, |index| {
        site_tiles.push(SiteTile {
            index: index as u32,
            x: (index % side) as u16,
            y: (index / side) as u16,
        });
    });
    run_ca_cached(
        map,
        centroid,
        polygon,
        &site_tiles,
        iterations,
        random_points,
        rng,
    )
}

pub(in crate::vanilla) fn run_ca_cached(
    map: &mut SurfaceTerrain,
    centroid: [f32; 2],
    polygon: &[[f32; 2]],
    site_tiles: &[SiteTile],
    iterations: u8,
    random_points: Option<usize>,
    rng: &mut WorldRng,
) -> Result<()> {
    ensure!(
        iterations > 0,
        "cave room automaton needs at least one round"
    );
    if polygon.len() < 3 {
        return Ok(());
    }
    let extent = |axis: usize| {
        polygon
            .iter()
            .map(|p| p[axis])
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), v| {
                (lo.min(v), hi.max(v))
            })
    };
    let [(min_x, max_x), (min_y, max_y)] = [0, 1].map(extent);
    let x0 = min_x.ceil() as usize;
    let y0 = min_y.ceil() as usize;
    let width = (max_x - min_x) as usize;
    let height = (max_y - min_y) as usize;
    if width == 0 || height == 0 {
        return Ok(());
    }
    // Native cells spread throughout this rectangle. The polygon and site radius
    // constrain random starts and the final writes, but can be crossed during a round.
    let stride = height + 2;
    let mut current = vec![0_u8; (width + 2) * stride];
    let local = |x, y| (x + 1) * stride + y + 1;
    let right = (max_x as usize).saturating_sub(1);
    let bottom = (max_y as usize).saturating_sub(1);
    let mut cells = Vec::with_capacity(site_tiles.len());
    for &tile in site_tiles {
        let (x, y) = (usize::from(tile.x), usize::from(tile.y));
        if (x0..right).contains(&x) && (y0..bottom).contains(&y) {
            cells.push((local(x - x0, y - y0), tile.index as usize));
        }
    }
    if let Some(count) = random_points {
        shuffle_native(&mut cells, || rng.next_word());
        for &(i, _) in cells.iter().take(count) {
            current[i] = 5;
        }
    } else {
        let x = (centroid[0] - min_x) as usize;
        let y = (centroid[1] - min_y) as usize;
        ensure!(
            x < width && y < height,
            "cave room centroid outside automaton"
        );
        current[local(x, y)] = 5;
    }
    let mut next = current.clone();
    for _ in 0..iterations {
        for x in 0..width {
            for y in 0..height {
                let i = local(x, y);
                let state = current[i];
                next[i] = if state == 5 {
                    5
                } else {
                    let west = i - stride;
                    let east = i + stride;
                    let peak = current[west - 1]
                        .max(current[west])
                        .max(current[west + 1])
                        .max(current[i - 1])
                        .max(current[i + 1])
                        .max(current[east - 1])
                        .max(current[east])
                        .max(current[east + 1]);
                    if peak >= 4 {
                        peak - (rng.next_word() % u32::from(peak - 1)) as u8
                    } else {
                        state
                    }
                };
            }
        }
        std::mem::swap(&mut current, &mut next);
    }
    for (i, index) in cells {
        if current[i] != 0 {
            map.tiles[index] = u16::from(current[i]);
            map.tiledata[index] &= !0x4000;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

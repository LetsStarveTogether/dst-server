#[cfg(test)]
use super::raster::visit_site_tiles;
use super::{
    points::{invalid_tile, shuffle_native},
    raster::SiteTile,
};

pub(in crate::vanilla) struct Reservation<'a> {
    pub radius: f32,
    /// The native origin check consults only IGNORE_IMPASSABLE (bit 0).
    pub start_mask: u8,
    /// Bits 0, 1 and 2 permit impassable, barren and reserved tiles within the square.
    pub fill_mask: u8,
    pub centered: bool,
    /// Oriented ground in column order. Zero leaves the current terrain in place.
    pub ground: &'a [u16],
}

/// Reserve the first suitable square and return its lower left tile.
#[cfg(test)]
pub(in crate::vanilla) fn reserve_space(
    side: u32,
    tiles: &mut [u16],
    tiledata: &mut [u16],
    position: [f32; 2],
    polygon: &[[f32; 2]],
    request: Reservation<'_>,
    next_word: impl FnMut() -> u32,
) -> Option<[i32; 2]> {
    let width = side as usize;
    let mut site_tiles = Vec::new();
    visit_site_tiles(side, position, polygon, |index| {
        site_tiles.push(SiteTile {
            index: index as u32,
            x: (index % width) as u16,
            y: (index / width) as u16,
        });
    });
    reserve_space_cached(
        side,
        tiles,
        tiledata,
        position,
        &site_tiles,
        request,
        next_word,
    )
}

/// Cached variant of `reserve_space` using precomputed `(index, x, y)` tiles for the site.
pub(in crate::vanilla) fn reserve_space_cached(
    side: u32,
    tiles: &mut [u16],
    tiledata: &mut [u16],
    position: [f32; 2],
    site_tiles: &[SiteTile],
    request: Reservation<'_>,
    next_word: impl FnMut() -> u32,
) -> Option<[i32; 2]> {
    let width = side as usize;
    let mut candidates: Vec<SiteTile> = if request.centered {
        let [sx, sy] = position.map(|v| v as u16);
        site_tiles
            .iter()
            .copied()
            .filter(|t| t.x == sx && t.y == sy)
            .collect()
    } else {
        site_tiles.to_vec()
    };
    shuffle_native(&mut candidates, next_word);

    for tile in candidates {
        let index = tile.index as usize;
        if request.start_mask & 1 == 0 && invalid_tile(tiles[index]) {
            continue;
        }
        let bounds = |coordinate: u16| {
            let value = f32::from(coordinate);
            ((value - request.radius + 0.5).floor() as i32)
                ..((value + request.radius + 0.5).floor() as i32)
        };
        let xs = bounds(tile.x);
        let ys = bounds(tile.y);
        if xs.start <= 0 || ys.start <= 0 || xs.end >= side as i32 - 1 || ys.end >= side as i32 - 1
        {
            continue;
        }
        let footprint = || {
            xs.clone()
                .flat_map(|x| ys.clone().map(move |y| y as usize * width + x as usize))
        };
        if footprint().any(|i| {
            request.fill_mask & 1 == 0 && invalid_tile(tiles[i])
                || request.fill_mask & 2 == 0 && tiledata[i] & 0x2000 != 0
                || request.fill_mask & 4 == 0 && tiledata[i] & 0x4000 != 0
        }) {
            continue;
        }
        for (offset, i) in footprint().enumerate() {
            tiledata[i] |= 0x4000;
            if let Some(&ground) = request.ground.get(offset)
                && ground != 0
            {
                tiles[i] = ground;
            }
        }
        return Some([xs.start, ys.start]);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_reservation_obeys_separate_origin_and_fill_masks() {
        // Build 763928, seed 12346, a reserved BGGrass tile tested with each mask pair.
        let polygon = [[1., 1.], [5., 1.], [5., 5.], [1., 5.]];
        for (tile, start_mask, fill_mask, accepted) in [
            (6, 4, 0, false),
            (6, 0, 4, true),
            (1, 0, 7, false),
            (1, 1, 4, false),
            (1, 1, 5, true),
            (201, 0, 4, true),
        ] {
            let request = Reservation {
                radius: 0.5,
                start_mask,
                fill_mask,
                centered: true,
                ground: &[],
            };
            let result = reserve_space(
                7,
                &mut [tile; 49],
                &mut [0x4000; 49],
                [3., 3.],
                &polygon,
                request,
                || panic!("a centered reservation used the RNG"),
            );
            assert_eq!(result, accepted.then_some([3, 3]));
        }
    }
}

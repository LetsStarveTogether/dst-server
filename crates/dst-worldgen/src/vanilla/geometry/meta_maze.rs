//! Choose the tiles and exits used by the cave's authored maze layouts.

use super::{
    maze::{MazePoint, MazeRegion},
    points::shuffle_native,
};

/// A usable tile is unvisited until a passage reaches it. The low four bits encode its exits.
const UNVISITED: u8 = 0x10;

/// GetPointsForMetaMaze selects a single connected component of complete squares.
pub(in crate::vanilla) fn points(
    region: &MazeRegion,
    tile_size: usize,
    mut next_word: impl FnMut() -> u32,
) -> Vec<MazePoint> {
    if tile_size == 0 {
        return Vec::new();
    }
    let [width, height] = region.size.map(|n| n / tile_size);
    let mut exits = vec![0u8; width * height];
    let mut candidates = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let first = y * tile_size * region.size[0] + x * tile_size;
            let fits = (0..tile_size).all(|row| {
                let from = first + row * region.size[0];
                region.mask[from..from + tile_size]
                    .iter()
                    .all(|&inside| inside)
            });
            if fits {
                let index = y * width + x;
                exits[index] = UNVISITED;
                candidates.push(index);
            }
        }
    }
    shuffle_native(&mut candidates, &mut next_word);
    let Some(&start) = candidates.last() else {
        return Vec::new();
    };

    exits[start] = 0;
    let mut path = vec![start];
    let mut available = Vec::with_capacity(4);
    while let Some(&i) = path.last() {
        let (x, y) = (i % width, i / width);
        available.clear();
        for (other, open, opposite) in [
            (i.checked_sub(width), 4, 1),
            ((y + 1 < height).then_some(i + width), 1, 4),
            ((x + 1 < width).then_some(i + 1), 2, 8),
            ((x > 0).then(|| i - 1), 8, 2),
        ] {
            if let Some(other) = other
                && exits[other] == UNVISITED
            {
                available.push((other, open, opposite));
            }
        }
        shuffle_native(&mut available, &mut next_word);
        if let Some(&(other, open, opposite)) = available.last() {
            exits[i] |= open;
            exits[other] = opposite;
            path.push(other);
        } else {
            path.pop();
        }
    }

    let mut points = Vec::new();
    for (i, &mask) in exits.iter().enumerate() {
        if mask == 0 || mask == UNVISITED {
            continue;
        }
        // For a dead end the game checks the flat grid index behind its closed wall.
        // A two-exit cell there makes this a boss room. The DFS start is never a boss.
        let behind = match mask {
            1 => i.checked_sub(width),
            2 => i.checked_sub(1),
            4 => Some(i + width),
            8 => Some(i + 1),
            _ => None,
        };
        let boss = i != start
            && behind
                .and_then(|n| exits.get(n))
                .is_some_and(|n| n.count_ones() == 2);
        let kind = i32::from(mask);
        points.push(MazePoint {
            x: (region.origin[0] + ((i % width) * tile_size) as f32) as i32,
            y: (region.origin[1] + ((i / width) * tile_size) as f32) as i32,
            kind: if boss { -kind } else { kind },
        });
    }
    // The native map groups by signed exit type. Tiles of the same type keep row order.
    points.sort_by_key(|point| point.kind);
    points
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::vanilla::{
        WorldRng,
        geometry::{raster::SiteTiles, site_cells},
        tests::{hex, small_cave_story},
    };

    #[test]
    fn cave_maze_points_and_random_continuations() -> anyhow::Result<()> {
        let templates = [
            "RuinedCity",
            "AtriumMazeRooms",
            "MilitaryMaze",
            "ArchiveMazeRooms",
        ];
        // Each offset and next word comes from a dedicated server stopped at the native call.
        for (seed, samples, expected) in [
            (
                12_346,
                [
                    (191_476, 106_322_295),
                    (191_498, 1_764_681_053),
                    (191_736, 3_032_654_530),
                    (191_772, 1_992_590_846),
                ],
                "0c7b29b48dfc39422e0cb2c512f54673173035b658e3ed64a558c6d2cf75620c",
            ),
            (
                318_735,
                [
                    (158_239, 615_468_122),
                    (158_239, 3_601_412_166),
                    (158_676, 1_753_103_878),
                    (158_421, 523_068_713),
                ],
                "07527ae278db359efad8b2db7688323253ad52ebf047377cb2b96909351a071e",
            ),
        ] {
            let story = small_cave_story(seed)?;
            let frame = story.terrain_frame()?;
            let cells = site_cells(frame.side, &frame.sites)?;
            let positions = frame.sites.iter().map(|s| [s.x as f32, s.y as f32]);
            let site_tiles = SiteTiles::new(frame.side, positions, &cells);
            let mut digest = Sha256::new();
            for (template, (offset, next)) in templates.into_iter().zip(samples) {
                let rooms: Vec<_> = frame
                    .sites
                    .iter()
                    .enumerate()
                    .filter_map(|(i, site)| {
                        (site.id.rsplit(':').next() == Some(template)).then_some(i)
                    })
                    .collect();
                let region = MazeRegion::from_rooms(&cells, &site_tiles, &rooms).unwrap();
                let mut rng = WorldRng::seeded(seed);
                for _ in 0..offset {
                    rng.next_word();
                }
                let result = points(&region, 8, || rng.next_word());
                assert_eq!(rng.next_word(), next, "{seed} / {template}");
                digest.update((result.len() as u32).to_le_bytes());
                for MazePoint { x, y, kind } in result {
                    for v in [x, y, kind] {
                        digest.update(v.to_le_bytes());
                    }
                }
            }
            assert_eq!(hex(&digest.finalize()), expected, "seed {seed}");
        }
        Ok(())
    }
}

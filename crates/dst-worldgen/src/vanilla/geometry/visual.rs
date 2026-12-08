//! The visual ground check in forest_map.lua after GlobalPostPopulate.

use std::collections::BTreeMap;

use crate::vanilla::{GroundEntity, map::impassable};

pub(in crate::vanilla) fn remove_from_impassable(
    side: u32,
    tiles: &[u16],
    entities: &mut BTreeMap<&'static str, Vec<GroundEntity>>,
) {
    let half = f64::from(side) * 0.5;
    for group in entities.values_mut() {
        group.retain(|entity| {
            let position = [entity.x, entity.z].map(|v| v / 4.0 + half);
            !impassable(visual_tile(side, tiles, position))
        });
    }
}

fn visual_tile(side: u32, tiles: &[u16], position: [f64; 2]) -> u16 {
    let [x, y] = position.map(|v| v as f32 + 0.5);
    let (col, row) = (x as i32, y as i32);
    let at = |col: i32, row: i32| {
        ((0..side as i32).contains(&col) && (0..side as i32).contains(&row))
            .then(|| tiles[row as usize * side as usize + col as usize])
    };
    let Some(center) = at(col, row) else { return 1 };
    if !impassable(center) {
        return center;
    }
    let offset = |frac: f32| i32::from(frac > 0.76) - i32::from(frac < 0.24);
    let neighbor = at(col + offset(x - col as f32), row + offset(y - row as f32));
    // Build 763928 compares numeric tile IDs here, including at ocean and dock borders.
    center.max(neighbor.unwrap_or(center))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coastal_cleanup_retains_the_native_entities_in_order() {
        // A 763928 world at GlobalPostPopulate, with one isolated center and west neighbor per case.
        let width = 441;
        let mut tiles = vec![1; width * width];
        let mut group = Vec::new();
        for (i, (center, west, dx)) in [
            (1, 7, 0.0),
            (1, 7, -0.3),
            (200, 4, -0.3),
            (200, 201, -0.3),
            (201, 200, -0.3),
            (4, 200, -0.3),
            (128, 200, -0.3),
            (14595, 201, -0.3),
            (1, 263, -0.3),
            (200, 263, -0.3),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 12 + (i + 1) * 3;
            tiles[14 * width + x] = center;
            tiles[14 * width + x - 1] = west;
            group.push(GroundEntity {
                prefab: "sample",
                x: (x as f64 + dx - 220.5) * 4.0,
                z: -826.0,
                properties: Default::default(),
            });
        }
        let expected = [2, 4, 5, 6, 9, 10].map(|i| group[i - 1].x);
        let mut entities = BTreeMap::from([("sample", group)]);
        remove_from_impassable(width as u32, &tiles, &mut entities);
        assert_eq!(
            entities["sample"].iter().map(|e| e.x).collect::<Vec<_>>(),
            expected
        );

        // The original switches independently on both axes near the edges of a tile.
        tiles[13 * width + 14] = 1;
        tiles[13 * width + 13] = 8;
        tiles[12 * width + 13] = 7;
        for (dx, dy, expected) in [(-0.260002, 0.0, 8), (-0.259998, 0.0, 1), (-0.30, -0.30, 7)] {
            assert_eq!(
                visual_tile(width as u32, &tiles, [14.0 + dx, 13.0 + dy]),
                expected
            );
        }
    }
}

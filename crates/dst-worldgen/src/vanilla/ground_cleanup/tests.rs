use super::{GroundCleanup, clean_ground, remove_disconnected};
use crate::vanilla::{SurfaceTerrain, tests::tile_digest};

/// Continue the seed-to-ConvertGround reference test with its already generated terrain.
pub(in crate::vanilla) fn verify_native(map: &mut SurfaceTerrain) {
    let (singles, tiles) = match map.seed {
        12346 => (
            4,
            "04cf536a78ec35907a13921233ac15e09b7ad807dcbca1ad340d764191533475",
        ),
        81731 => (
            0,
            "6c15fa0450f7957b5656aa76eaf9dcc8e533161a9b96ca3e846355ae8073c43b",
        ),
        947801 => (
            8,
            "5dd9d33ff0bd91a6dacf0361efce7b2222212e8674e83c5d34559ec84ea148c1",
        ),
        240731 => (
            2,
            "75acf3e22e117ea2223f4421fb45a80ffed18482c34a014ed56267d32c10d83c",
        ),
        580927 => (
            2,
            "080042788559f6b80ce0e941584ff0b6406482e98a376c1df3765cb63790e289",
        ),
        _ => return,
    };
    let size = [map.side; 2];
    let flags = map.tiledata.clone();
    let mut protected = Vec::new();
    let result = clean_ground(
        size,
        &mut map.tiles,
        &mut map.tiledata,
        &mut protected,
        None,
    )
    .unwrap();
    assert_eq!(
        result,
        GroundCleanup {
            singles_replaced: singles,
            disconnected_replaced: None,
            retry: false
        }
    );
    assert_eq!(tile_digest(&map.tiles), tiles, "seed {}", map.seed);
    assert!(
        map.tiledata == flags,
        "packed flags changed for seed {}",
        map.seed
    );

    if map.seed == 81731 {
        // A second native run used keep_disconnected_tiles=false and START=(66.87,91.90).
        let result = clean_ground(
            size,
            &mut map.tiles,
            &mut map.tiledata,
            &mut protected,
            Some([66, 91]),
        )
        .unwrap();
        assert_eq!(
            result,
            GroundCleanup {
                singles_replaced: 0,
                disconnected_replaced: Some(3085),
                retry: false
            }
        );
        assert_eq!(
            tile_digest(&map.tiles),
            "9eb4e1bcdbb697fd2b44bee5c9793ab1c522538508986af52029449b83d252b4"
        );
        assert_eq!(
            tile_digest(&map.tiledata),
            "dace41a18bb7e190b9d0a52c3d1274529ae1527b5d6447023617aed3c3e8b026"
        );
    }
}

#[test]
fn diagonal_fake_ground_connects_land_and_safe_tiles_survive_individually() {
    let width = 11;
    let height = 9;
    let at = |x, y| y * width + x;
    let start = at(2, 3);
    let mut tiles = vec![1; width * height];
    let mut flags = vec![0x4113; width * height];
    for (x, y, tile) in [
        (2, 3, 6),
        (3, 4, 6),
        (4, 5, 200),
        (5, 6, 8450),
        (8, 1, 6),
        (9, 1, 6),
    ] {
        tiles[at(x, y)] = tile;
    }
    let mut expected = tiles.clone();
    expected[at(9, 1)] = 1;
    assert_eq!(
        remove_disconnected(width, height, &mut tiles, &mut flags, &[at(8, 1)], start),
        1
    );
    assert_eq!(tiles, expected);
    assert_eq!(flags[at(8, 1)], 0x4113);
    assert_eq!(flags[at(9, 1)], 0x6113);

    tiles.fill(1);
    tiles[start] = 6;
    assert_eq!(
        remove_disconnected(width, height, &mut tiles, &mut flags, &[], start),
        1
    );
}

#[test]
fn retries_only_above_five_percent_and_clears_protection_on_success() {
    for (count, retry) in [(20, false), (21, true)] {
        let mut tiles = vec![1; 400];
        let mut flags = vec![0; 400];
        for i in 0..count {
            tiles[(12 + i / 5) * 20 + 12 + i % 5] = 6;
        }
        let mut protected = vec![0];
        let outcome = clean_ground(
            [20, 20],
            &mut tiles,
            &mut flags,
            &mut protected,
            Some([2, 2]),
        )
        .unwrap();
        assert_eq!(
            outcome,
            GroundCleanup {
                singles_replaced: 0,
                disconnected_replaced: Some(count),
                retry
            }
        );
        assert_eq!(!protected.is_empty(), retry);
    }
}

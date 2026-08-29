use super::{GroundCleanup, clean_ground, remove_disconnected};
use crate::vanilla::{SurfaceTerrain, tests::tile_digest};

/// Continue the seed-to-ConvertGround reference test with its already generated terrain.
pub(in crate::vanilla) fn verify_native(map: &mut SurfaceTerrain) {
    let (singles, tiles) = match map.seed {
        12346 => (
            4,
            "8e34654ca9b23f6e173f11a0a612db6b450f358ec0973a7f9f81a4643f6b52c5",
        ),
        81731 => (
            0,
            "49d850a7f29663717afdeff5919c5bbfe968af25b7f2a763c8dd5b95ef9752b5",
        ),
        947801 => (
            11,
            "b53f7bfc42b78d359da99ee9f4358bdd7a598721814ed9cd49cf2e2ad7649aca",
        ),
        240731 => (
            2,
            "eb1297ddaf6f316c9a7c9dc4f599fa817b1417a0fee828a0c8da3e9f46b47427",
        ),
        580927 => (
            2,
            "146850dcb48ac550ae79f99c2b8bb49f281f1e86d490782cbe703342e1c24334",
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
            "4e78194704589136eb43a683e836771eb99fe303f73162b839f0d768c6fc7213"
        );
        assert_eq!(
            tile_digest(&map.tiledata),
            "7a9e83d72c2e52a7f72427f3e78818c5c1185059bb4339e2e390e44892d51b3b"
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
fn edge_tiles_do_not_wrap_or_connect_an_isolated_start_to_itself() {
    let mut tiles = [6, 1, 1, 6, 1, 200, 1, 1];
    let mut flags = [0; 8];
    assert_eq!(remove_disconnected(4, 2, &mut tiles, &mut flags, &[], 0), 1);
    assert_eq!(tiles, [6, 1, 1, 1, 1, 200, 1, 1]);
    assert_eq!(flags, [0, 0, 0, 0x2000, 0, 0, 0, 0]);

    assert_eq!(remove_disconnected(1, 1, &mut [6], &mut [0], &[], 0), 1);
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

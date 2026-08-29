use super::*;
use crate::vanilla::{TerrainStage, geometry::raster::site_tiles, tests::hex};
use sha2::{Digest, Sha256};

#[test]
fn cave_room_states_match_the_native_grid_and_random_stream() {
    // Build 763928. Read GetTile immediately after the natural GreenMushNoise in cave 12346.
    // In cave 318735, call math.randomseed(17) and RunCA(id, 90, 1, 1) on SpiderLand
    // SpiderIncursion to fill its whole writable area. Hash (x, y, tile) in column order.
    let cases = [
        (
            12346,
            187627,
            8,
            Some(2),
            [244.78214, 67.72992],
            [242.21689, 67.853546],
            [
                [250.59091, 65.295456],
                [252.35492, 71.028496],
                [245.53226, 74.17742],
                [231.92857, 69.64286],
                [229.55405, 67.74324],
                [241.95653, 60.97826],
            ],
            112,
            1400034026,
            "c9c2e693a3dc1eb197147c0b103d7bc4bcdd41da5e4004ff3ed62b6ed36c0c14",
        ),
        (
            17,
            0,
            90,
            None,
            [327.8689, 92.16409],
            [333.17004, 96.78249],
            [
                [351.5909, 95.204544],
                [340.41803, 105.18033],
                [324.33194, 107.86134],
                [322.0, 104.045456],
                [322.0, 86.875],
                [326.0, 84.541664],
            ],
            415,
            1309920895,
            "db3293989041750340723b2689a8a1681b227cf8180223b8365b3207fd1c5821",
        ),
    ];
    for (seed, skip, rounds, random, position, centroid, polygon, count, next, expected) in cases {
        let side = 360_u16;
        let mut map = SurfaceTerrain {
            seed,
            side: u32::from(side),
            stage: TerrainStage::Connected,
            tiles: vec![15; usize::from(side).pow(2)],
            tiledata: vec![0x5aff; usize::from(side).pow(2)],
            ground: None,
            populated_rooms: None,
            ocean_entities: None,
        };
        let mut rng = WorldRng::seeded(seed);
        for _ in 0..skip {
            rng.next_word();
        }
        let tiles = site_tiles(map.side, position, &polygon);
        run_ca(
            &mut map, centroid, &polygon, &tiles, rounds, random, &mut rng,
        )
        .unwrap();
        let mut hash = Sha256::new();
        let mut written = 0;
        for x in 0..side {
            for y in 0..side {
                let i = usize::from(y) * usize::from(side) + usize::from(x);
                let tile = map.tiles[i];
                if tile == 15 {
                    assert_eq!(map.tiledata[i], 0x5aff);
                } else {
                    assert_eq!(map.tiledata[i], 0x1aff);
                    written += 1;
                    for value in [x, y, tile] {
                        hash.update(value.to_le_bytes());
                    }
                }
            }
        }
        assert_eq!(written, count);
        assert_eq!(hex(&hash.finalize()), expected);
        assert_eq!(rng.next_word(), next);
    }
}

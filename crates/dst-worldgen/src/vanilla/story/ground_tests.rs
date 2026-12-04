use std::fmt::Write;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{hex, tile_digest};
use crate::vanilla::story::{
    CaveStory, ConnectedRegions, EncodedTopology, GroundLayout, LayoutRule, SurfaceTerrain,
    TileFrame, WorldRng, ground, terrain::Terrain,
};

#[derive(Deserialize)]
pub(super) struct Reference {
    count: usize,
    rules_sha256: String,
    first_sha256: String,
    all_sha256: String,
    tiles_sha256: String,
    tiledata_sha256: String,
    nodeid_sha256: Option<String>,
    next_word: Option<u32>,
}

fn layout_digest(layouts: &[GroundLayout]) -> String {
    let mut rows = String::new();
    for layout in layouts {
        write!(rows, "L\t{}\t{}\t", layout.room, layout.layout).unwrap();
        match layout.origin {
            Some([x, y]) => writeln!(rows, "{x},{y}").unwrap(),
            None => rows.push_str("-\n"),
        }
        for entity in &layout.entities {
            let mut properties = Value::Object(entity.properties.clone());
            properties.sort_all_objects();
            writeln!(
                rows,
                "E\t{}\t{:016x}\t{:016x}\t{}",
                entity.prefab,
                entity.x.to_bits(),
                entity.z.to_bits(),
                properties
            )
            .unwrap();
        }
    }
    hex(&Sha256::digest(rows))
}

pub(super) fn verify(
    connected: &ConnectedRegions<'_>,
    frame: &TileFrame<'_>,
    terrain: &Terrain<'_>,
    mut map: SurfaceTerrain,
    rng: &mut WorldRng,
    expected: &Reference,
) {
    let seed = map.seed;
    if seed == 580927 {
        // The moon island puts its disconnected beach room after both siblings in this seed.
        let rows = terrain.landmasses().adjacency().unwrap();
        assert_eq!(
            hex(&Sha256::digest(serde_json::to_vec(&rows).unwrap())),
            "815619433b05975ecc4b3efa9f7652f35768ab52b88b3e66fbd1ae6bb2487521",
            "saved room adjacency {seed}"
        );
    }
    let ground =
        ground::place(connected, frame, terrain, &mut map, rng, usize::MAX, false).unwrap();
    if let Some(expected) = &expected.nodeid_sha256 {
        assert_eq!(
            tile_digest(&ground.node_id_tiles),
            *expected,
            "post-layout node ids {seed}"
        );
    }
    verify_result(
        connected.ground_layout_rules(),
        &ground.layouts,
        &map,
        rng,
        expected,
    );
    crate::vanilla::ground_cleanup::tests::verify_native(&mut map);
}

pub(super) fn verify_cave(
    story: &CaveStory,
    topology: &EncodedTopology<'_>,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
    expected: &Reference,
) {
    let layouts = ground::place_cave(story, topology, terrain, map, rng).unwrap();
    verify_result(story.ground_layout_rules(), &layouts, map, rng, expected);
}

fn verify_result(
    layout_rules: Vec<LayoutRule<'_>>,
    places: &[GroundLayout],
    map: &SurfaceTerrain,
    rng: &WorldRng,
    expected: &Reference,
) {
    let seed = map.seed;
    let mut rules = Sha256::new();
    for rule in layout_rules {
        rules.update(rule.room);
        rules.update([0]);
        rules.update(rule.layout);
        rules.update(b"\n");
    }
    assert_eq!(
        hex(&rules.finalize()),
        expected.rules_sha256,
        "layout rules {seed}"
    );
    if let Some(expected) = expected.next_word {
        assert_eq!(rng.clone().next_word(), expected, "post-layout rng {seed}");
    }
    assert_eq!(places.len(), expected.count, "layout count {seed}");
    assert_eq!(
        layout_digest(&places[..1]),
        expected.first_sha256,
        "first layout {seed}"
    );
    assert_eq!(
        layout_digest(places),
        expected.all_sha256,
        "all layouts {seed}"
    );
    assert_eq!(
        tile_digest(&map.tiles),
        expected.tiles_sha256,
        "post-layout tiles {seed}"
    );
    assert_eq!(
        tile_digest(&map.tiledata),
        expected.tiledata_sha256,
        "post-layout tiledata {seed}"
    );
}

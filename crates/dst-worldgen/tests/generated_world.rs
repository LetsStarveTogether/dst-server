use std::collections::BTreeMap;

use WorldValue::{Grid, Number};
use anyhow::Result;
use dst_worldgen::{
    GeneratedWorld, GridLayer, Layer, MapFields, MapStage, WorldKey, WorldValue, compare_generated,
    decode,
};

#[test]
fn writes_generated_fields_including_grids_typed_keys_and_entity_references() -> Result<()> {
    let map = WorldValue::named([
        ("prefab", "forest".into()),
        ("width", Number(2.0)),
        ("height", Number(1.0)),
        ("tiles", Grid(vec![6, 8449])),
        ("tiledata", Grid(vec![65535, 2])),
        ("nodeidtilemap", Grid(vec![1, 0])),
        ("nav", Grid(vec![32767, 65534])),
        (
            "topology",
            WorldValue::named([("ids", WorldValue::array(["Mainland".into()]))]),
        ),
    ]);
    let record = WorldValue::Table(BTreeMap::from([
        (WorldKey::Index(3), Number(18.0)),
        (WorldKey::Name("3".into()), "洞穴\0后续 1\n\t\\\"".into()),
        (
            WorldKey::Name("teleporter".into()),
            WorldValue::named([("target", Number(18.0))]),
        ),
    ]));
    let world = GeneratedWorld {
        fields: BTreeMap::from([
            ("map".into(), map),
            (
                "meta".into(),
                WorldValue::named([("session_identifier", "0123456789ABCDEF".into())]),
            ),
            (
                "world_network".into(),
                WorldValue::named([(
                    "persistdata",
                    WorldValue::named([("season", "spring".into())]),
                )]),
            ),
        ]),
        entities: BTreeMap::from([(
            "wormhole".into(),
            WorldValue::array([
                WorldValue::named([
                    ("id", Number(9.0)),
                    ("x", Number(1.5)),
                    ("z", Number(-2.0)),
                    ("data", record),
                ]),
                WorldValue::named([
                    ("x", Number(0.0)),
                    ("z", Number(2.0)),
                    ("id", Number(18.0)),
                    (
                        "data",
                        WorldValue::named([(
                            "teleporter",
                            WorldValue::named([("target", Number(9.0))]),
                        )]),
                    ),
                ]),
            ]),
        )]),
    };
    let bytes = world.to_bytes()?;
    assert_eq!(bytes.last(), Some(&0));
    let mut loaded = GeneratedWorld::from_bytes(&bytes)?;
    assert_eq!(loaded, world);
    loaded.fields.insert(
        "world_network".into(),
        WorldValue::named([("season", "winter".into())]),
    );
    let edited = loaded.to_bytes()?;
    let changes = compare_generated(&bytes, &edited)?;
    assert_eq!(changes.sections, ["world_network"]);
    assert!(changes.prefabs.is_empty());

    let fields = MapFields {
        grids: [GridLayer::NodeIdTileMap].into(),
        prefabs: ["missing".into(), "wormhole".into()].into(),
        ..Default::default()
    };
    let view = decode(&edited, &fields)?;
    assert_eq!(view.origin.stage, MapStage::Saved);
    assert_eq!(view.tiles, [6, 8449]);
    assert_eq!(
        view.grids[&GridLayer::NodeIdTileMap],
        Layer::Present(vec![1, 0])
    );
    assert_eq!(view.grid_node_ids, Some(serde_json::json!(["Mainland"])));
    assert_eq!(view.entities["missing"], Layer::Present(Vec::new()));
    let Layer::Present(wormholes) = &view.entities["wormhole"] else {
        panic!("missing wormholes")
    };
    assert_eq!(
        wormholes
            .iter()
            .map(|e| (e.id, e.target))
            .collect::<Vec<_>>(),
        [(Some(9), Some(18)), (Some(18), Some(9))]
    );
    let Some(WorldValue::Table(map)) = loaded.fields.get_mut("map") else {
        unreachable!()
    };
    map.insert(WorldKey::Name("nav".into()), Grid(vec![1]));
    assert!(
        loaded
            .to_bytes()
            .unwrap_err()
            .to_string()
            .contains("map.nav")
    );
    Ok(())
}

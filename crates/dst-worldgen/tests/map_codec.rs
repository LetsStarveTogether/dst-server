use anyhow::Result;
use ciborium::Value;
use dst_worldgen::{GridLayer, Layer, MapOrigin, MapView, Road};
use serde_json::json;

fn field<'a>(map: &'a mut Value, name: &str) -> &'a mut Value {
    let (_, value) = map
        .as_map_mut()
        .unwrap()
        .iter_mut()
        .find(|(k, _)| k.as_text() == Some(name))
        .unwrap();
    value
}

fn encode(document: &Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    ciborium::into_writer(document, &mut bytes).unwrap();
    bytes
}

#[test]
fn wire_types_and_layer_meaning_survive_reordered_fields() -> Result<()> {
    let map = MapView {
        width: 2,
        height: 1,
        tiles: vec![12, 0xabcd],
        grids: [
            (GridLayer::TileData, Layer::Present(vec![0, u16::MAX])),
            (GridLayer::Nav, Layer::Missing),
            (GridLayer::NodeIdTileMap, Layer::NotRequested),
        ]
        .into(),
        topology: Layer::Present(json!({"weight":0.125,"id":u64::MAX,"empty":[]})),
        ..Default::default()
    };
    let mut doc: Value = ciborium::from_reader(map.to_cbor()?.as_slice())?;
    assert_eq!(
        *field(&mut doc, "tiles"),
        Value::Tag(69, Box::new(Value::Bytes(vec![12, 0, 0xcd, 0xab])))
    );
    let topology = field(field(&mut doc, "topology"), "value");
    assert_eq!(field(topology, "id").as_integer(), Some(u64::MAX.into()));
    assert_eq!(field(topology, "weight").as_float(), Some(0.125));
    field(field(&mut doc, "grids"), "tiledata")
        .as_map_mut()
        .unwrap()
        .reverse();
    assert_eq!(MapView::from_cbor(&encode(&doc))?, map);

    let tiles = field(&mut doc, "tiles").clone();
    for invalid in [
        Value::Bytes(vec![0; 4]),
        Value::Tag(69, Box::new(Value::Array(vec![1.into(), 2.into()]))),
        Value::Tag(69, Box::new(Value::Bytes(vec![0; 3]))),
        Value::Tag(69, Box::new(Value::Bytes(vec![0; 2]))),
    ] {
        *field(&mut doc, "tiles") = invalid;
        assert!(MapView::from_cbor(&encode(&doc)).is_err());
    }
    *field(&mut doc, "tiles") = tiles;
    *field(field(field(&mut doc, "grids"), "tiledata"), "value") =
        Value::Tag(69, Box::new(Value::Bytes(vec![0; 2])));
    assert!(MapView::from_cbor(&encode(&doc)).is_err());
    let mut bytes = map.to_cbor()?;
    bytes.push(0);
    assert!(MapView::from_cbor(&bytes).is_err());
    Ok(())
}

fn map_with_json_fields() -> MapView {
    MapView {
        width: 1,
        height: 1,
        tiles: vec![1],
        origin: MapOrigin {
            seed: Some(json!(null)),
            ..Default::default()
        },
        grid_node_ids: Some(json!([null, true, "01", i64::MIN, f64::MAX])),
        topology: Layer::Present(json!({"$serde_json::private::Number": "123"})),
        adjacency: Layer::Present(json!(null)),
        ..Default::default()
    }
}

#[test]
fn cbor_preserves_json_nulls_and_literal_object_keys() -> Result<()> {
    let map = map_with_json_fields();
    assert_eq!(MapView::from_cbor(&map.to_cbor()?)?, map);
    Ok(())
}

#[test]
fn json_retains_arbitrary_precision_and_optional_null_semantics() -> Result<()> {
    let mut map = map_with_json_fields();
    map.topology = Layer::Present(json!(u128::MAX));
    assert!(map.to_cbor().is_err());
    let decoded: MapView = serde_json::from_slice(&serde_json::to_vec(&map)?)?;
    assert_eq!(decoded.topology, map.topology);
    assert_eq!(decoded.origin.seed, None);
    Ok(())
}

#[test]
fn cbor_rejects_duplicate_map_keys() -> Result<()> {
    let road = Road {
        weight: 1.0,
        points: vec![],
    };
    let map = MapView {
        roads: Layer::Present([(1, road)].into()),
        tile_names: [(1, "GRASS".into())].into(),
        grids: [(GridLayer::Nav, Layer::Present(vec![1]))].into(),
        entities: [("portal".into(), Layer::Missing)].into(),
        ..map_with_json_fields()
    };
    let doc: Value = ciborium::from_reader(map.to_cbor()?.as_slice())?;
    assert_eq!(MapView::from_cbor(&encode(&doc))?, map);
    for path in [
        &["roads", "value"][..],
        &["tile_names"],
        &["grids"],
        &["entities"],
    ] {
        let mut bad = doc.clone();
        let entries = path
            .iter()
            .fold(&mut bad, |v, key| field(v, key))
            .as_map_mut()
            .unwrap();
        entries.push(entries[0].clone());
        if path[0] == "roads" {
            *field(&mut entries[0].1, "weight") = Value::Float(f64::NAN);
        }
        assert!(MapView::from_cbor(&encode(&bad)).is_err(), "{path:?}");
    }
    Ok(())
}

#[test]
fn cbor_rejects_unrepresentable_numbers_and_duplicate_keys_in_json_fields() -> Result<()> {
    let doc: Value = ciborium::from_reader(map_with_json_fields().to_cbor()?.as_slice())?;
    for path in [
        &["origin", "seed"][..],
        &["grid_node_ids"],
        &["topology", "value"],
        &["adjacency", "value"],
    ] {
        for invalid in [
            Value::Float(f64::NAN),
            Value::Array(vec![Value::Float(f64::INFINITY)]),
            Value::Map(vec![("x".into(), Value::Float(f64::NEG_INFINITY))]),
            Value::from(i128::from(i64::MIN) - 1),
            Value::from(u128::from(u64::MAX) + 1),
            Value::Array(vec![Value::Map(vec![
                ("id".into(), 1.into()),
                ("id".into(), 1.into()),
            ])]),
        ] {
            let mut bad = doc.clone();
            *path.iter().fold(&mut bad, |v, key| field(v, key)) = invalid;
            assert!(
                MapView::from_cbor(&encode(&bad)).is_err(),
                "{path:?}: {bad:?}"
            );
        }
    }
    Ok(())
}

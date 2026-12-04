use anyhow::Result;
use ciborium::Value;
use dst_worldgen::{GridLayer, Layer, MapView};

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
        topology: Layer::Present(serde_json::json!({"weight":0.125,"id":u64::MAX,"empty":[]})),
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

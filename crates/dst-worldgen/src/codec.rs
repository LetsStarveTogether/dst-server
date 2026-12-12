//! Portable map views. The native world reader owns the projection from game data.

use std::{borrow::Cow, collections::BTreeMap};

use anyhow::{Context, Result, ensure};
use ciborium::tag::Required;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser::Error as _};
use serde_json::Value;

use crate::{GridLayer, Layer, MAX_SAVE_BYTES, MapFields, MapView, Road};

/// Read a standalone native world, a CBOR view or an SVG containing one.
/// Stored views already contain their selected fields.
pub fn decode(bytes: &[u8], fields: &MapFields) -> Result<MapView> {
    if matches!(bytes.first(), Some(0xa0..=0xbf)) || bytes.starts_with(&[0xd9, 0xd9, 0xf7]) {
        MapView::from_cbor(bytes)
    } else if bytes
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(bytes)
        .trim_ascii_start()
        .starts_with(b"<")
    {
        MapView::from_svg(bytes)
    } else {
        crate::decode_world(bytes, fields)
    }
}

impl MapView {
    /// Encode the selected layers, their availability and their original coordinates.
    pub fn to_cbor(&self) -> Result<Vec<u8>> {
        self.validate_document()?;
        let mut bytes = Vec::new();
        ciborium::into_writer(self, &mut bytes).context("encode CBOR map")?;
        ensure!(
            bytes.len() <= MAX_SAVE_BYTES,
            "CBOR map exceeds the file size limit"
        );
        Ok(bytes)
    }

    /// Read one complete CBOR map document.
    pub fn from_cbor(mut bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_SAVE_BYTES,
            "CBOR map exceeds the file size limit"
        );
        let map: Self = ciborium::from_reader(&mut bytes).context("decode CBOR map")?;
        ensure!(bytes.is_empty(), "trailing bytes after CBOR map");
        map.validate_document()?;
        Ok(map)
    }

    fn validate_document(&self) -> Result<()> {
        self.validate_terrain()?;
        if let Some(point) = self.hermit_island {
            ensure!(
                point.into_iter().all(f64::is_finite),
                "non-finite island coordinate"
            );
        }
        for (name, layer) in &self.grids {
            if let Layer::Present(cells) = layer {
                ensure!(
                    cells.len() == self.tiles.len(),
                    "{} length does not match map dimensions",
                    name.as_str()
                );
            }
        }
        if let Layer::Present(roads) = &self.roads {
            for (id, road) in roads {
                ensure!(road.weight.is_finite(), "non-finite weight for road {id}");
                ensure!(
                    road.points.iter().flatten().all(|v| v.is_finite()),
                    "non-finite coordinate for road {id}"
                );
            }
        }
        for (prefab, layer) in &self.entities {
            if let Layer::Present(entities) = layer {
                ensure!(
                    entities.iter().all(|e| e.x.is_finite() && e.z.is_finite()),
                    "non-finite coordinate for prefab {prefab:?}"
                );
            }
        }
        Ok(())
    }
}

/// Row-major little-endian u16 bytes shared by the native writer, CBOR and Python.
pub fn grid_bytes(cells: &[u16]) -> Cow<'_, [u8]> {
    #[cfg(target_endian = "little")]
    {
        Cow::Borrowed(bytemuck::cast_slice(cells))
    }
    #[cfg(target_endian = "big")]
    {
        Cow::Owned(cells.iter().flat_map(|v| v.to_le_bytes()).collect())
    }
}

pub(crate) fn read_cells(bytes: &[u8]) -> Result<Vec<u16>> {
    let (pairs, remainder) = bytes.as_chunks::<2>();
    ensure!(remainder.is_empty(), "odd byte count in u16 grid");
    Ok(pairs.iter().copied().map(u16::from_le_bytes).collect())
}

pub(super) mod cells {
    use super::*;

    // RFC 8746. A tagged byte string can be decoded directly into cells.
    const UINT16_LE: u64 = 69;
    struct LittleEndian<T>(T);

    impl Serialize for LittleEndian<&[u16]> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_bytes(&grid_bytes(self.0))
        }
    }

    impl<'de> Deserialize<'de> for LittleEndian<Vec<u16>> {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct ByteString;
            impl de::Visitor<'_> for ByteString {
                type Value = Vec<u16>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a little-endian u16 byte string")
                }
                fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Vec<u16>, E> {
                    read_cells(bytes).map_err(E::custom)
                }
            }
            deserializer.deserialize_byte_buf(ByteString).map(Self)
        }
    }

    pub fn serialize<S: Serializer>(cells: &[u16], serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            return cells.serialize(serializer);
        }
        Required::<_, UINT16_LE>(LittleEndian(cells)).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u16>, D::Error> {
        if deserializer.is_human_readable() {
            return Vec::deserialize(deserializer);
        }
        let Required(LittleEndian(cells)) = Required::<_, UINT16_LE>::deserialize(deserializer)?;
        Ok(cells)
    }
}

struct MapVisitor<K, V, T> {
    values: BTreeMap<K, T>,
    convert: fn(V) -> T,
}

impl<'de, K: Ord + Deserialize<'de>, V: Deserialize<'de>, T> de::Visitor<'de>
    for MapVisitor<K, V, T>
{
    type Value = BTreeMap<K, T>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a map with unique keys")
    }

    fn visit_map<A: de::MapAccess<'de>>(mut self, mut map: A) -> Result<Self::Value, A::Error> {
        while let Some(key) = map.next_key()? {
            let std::collections::btree_map::Entry::Vacant(entry) = self.values.entry(key) else {
                return Err(de::Error::custom("duplicate map key"));
            };
            entry.insert((self.convert)(map.next_value()?));
        }
        Ok(self.values)
    }
}

pub(super) fn unique_map<'de, D, K, V>(d: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: Ord + Deserialize<'de>,
    V: Deserialize<'de>,
{
    d.deserialize_map(MapVisitor {
        values: BTreeMap::new(),
        convert: std::convert::identity,
    })
}

pub(super) fn roads<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Layer<BTreeMap<u32, Road>>, D::Error> {
    #[derive(Deserialize)]
    struct Roads(#[serde(deserialize_with = "unique_map")] BTreeMap<u32, Road>);
    Ok(Layer::<Roads>::deserialize(d)?.map(|Roads(roads)| roads))
}

pub(super) mod grids {
    use super::*;

    #[derive(Serialize)]
    struct GridRef<'a>(#[serde(serialize_with = "cells::serialize")] &'a [u16]);
    #[derive(Deserialize)]
    struct Grid(#[serde(deserialize_with = "cells::deserialize")] Vec<u16>);

    pub fn serialize<S: Serializer>(
        layers: &BTreeMap<GridLayer, Layer<Vec<u16>>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_map(
            layers
                .iter()
                .map(|(key, layer)| (key, layer.map_ref(|v| GridRef(v)))),
        )
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<GridLayer, Layer<Vec<u16>>>, D::Error> {
        d.deserialize_map(MapVisitor {
            values: BTreeMap::new(),
            convert: |layer: Layer<Grid>| layer.map(|Grid(v)| v),
        })
    }
}

// Decode the payload with its known type regardless of CBOR key order. Buffering an
// untyped `value` until `status` arrives would discard the semantic tag on a grid.
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Layer<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
            d: D,
        ) -> Result<Option<T>, D::Error> {
            T::deserialize(d).map(Some)
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Status {
            NotRequested,
            Missing,
            Present,
        }
        #[derive(Deserialize)]
        #[serde(bound(deserialize = "T: Deserialize<'de>"))]
        struct Fields<T> {
            status: Status,
            #[serde(default, deserialize_with = "present")]
            value: Option<T>,
        }
        let fields = Fields::<T>::deserialize(d)?;
        match (fields.status, fields.value) {
            (Status::NotRequested, None) => Ok(Self::NotRequested),
            (Status::Missing, None) => Ok(Self::Missing),
            (Status::Present, Some(v)) => Ok(Self::Present(v)),
            _ => Err(de::Error::custom("map layer status and value disagree")),
        }
    }
}

// serde_json's arbitrary_precision feature serializes numbers as private structs
// outside JSON. Emit the actual game integers and floats in portable documents.
struct Json<'a>(&'a Value);

impl Serialize for Json<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            return self.0.serialize(s);
        }
        match self.0 {
            Value::Number(n) => {
                if let Some(v) = n.as_u64() {
                    return s.serialize_u64(v);
                }
                if let Some(v) = n.as_i64() {
                    return s.serialize_i64(v);
                }
                let v = n
                    .as_f64()
                    .filter(|v| serde_json::Number::from_f64(*v).as_ref() == Some(n))
                    .ok_or_else(|| {
                        S::Error::custom("map number exceeds native numeric precision")
                    })?;
                s.serialize_f64(v)
            }
            Value::Array(a) => s.collect_seq(a.iter().map(Json)),
            Value::Object(o) => s.collect_map(o.iter().map(|(k, v)| (k, Json(v)))),
            v => v.serialize(s),
        }
    }
}

// Value::deserialize turns non-finite floats into null and treats some object keys as numbers.
struct BinaryJson(Value);

impl<'de> Deserialize<'de> for BinaryJson {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(JsonVisitor).map(Self)
    }
}

struct JsonVisitor;

impl<'de> de::Visitor<'de> for JsonVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value with finite native numbers")
    }
    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i128<E: de::Error>(self, v: i128) -> Result<Value, E> {
        i64::try_from(v).map(Value::from).map_err(E::custom)
    }
    fn visit_u128<E: de::Error>(self, v: u128) -> Result<Value, E> {
        u64::try_from(v).map(Value::from).map_err(E::custom)
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        serde_json::Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite map number"))
    }
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(BinaryJson(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut values = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let serde_json::map::Entry::Vacant(entry) = values.entry(key) else {
                return Err(de::Error::custom("duplicate JSON key"));
            };
            let BinaryJson(value) = map.next_value()?;
            entry.insert(value);
        }
        Ok(Value::Object(values))
    }
}

pub(super) mod json_option {
    use super::*;

    pub fn serialize<S: Serializer>(v: &Option<Value>, s: S) -> Result<S::Ok, S::Error> {
        v.as_ref().map(Json).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
        if d.is_human_readable() {
            return Option::deserialize(d);
        }
        d.deserialize_any(JsonVisitor).map(Some)
    }
}

pub(super) mod json_layer {
    use super::*;

    pub fn serialize<S: Serializer>(v: &Layer<Value>, s: S) -> Result<S::Ok, S::Error> {
        v.map_ref(Json).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Layer<Value>, D::Error> {
        if d.is_human_readable() {
            return Layer::deserialize(d);
        }
        Ok(Layer::<BinaryJson>::deserialize(d)?.map(|BinaryJson(v)| v))
    }
}

#[test]
fn portable_maps_reject_non_finite_road_and_entity_values() -> Result<()> {
    use crate::{ImageFormat, MapEntity, RenderOptions};
    use base64::{Engine, engine::general_purpose::STANDARD};

    let road = Road {
        weight: f64::MAX,
        points: vec![[f64::MIN, f64::MIN_POSITIVE]],
    };
    let entity = MapEntity {
        x: -f64::MIN_POSITIVE,
        z: f64::from_bits(1),
        id: None,
        target: None,
    };
    let cases = [
        (road.weight, f64::NAN),
        (road.points[0][0], f64::INFINITY),
        (road.points[0][1], f64::NEG_INFINITY),
        (entity.x, f64::NAN),
        (entity.z, f64::INFINITY),
    ];
    let map = MapView {
        width: 1,
        height: 1,
        tiles: vec![1],
        roads: Layer::Present([(1, road)].into()),
        entities: [("portal".into(), Layer::Present(vec![entity]))].into(),
        ..Default::default()
    };
    let options = RenderOptions {
        embed_map: true,
        ..Default::default()
    };
    let bytes = map.to_cbor()?;
    let svg = String::from_utf8(map.render(ImageFormat::Svg, &options)?)?;
    assert_eq!(MapView::from_cbor(&bytes)?, map);
    assert_eq!(MapView::from_svg(svg.as_bytes())?, map);

    for (value, invalid) in cases {
        let mut corrupt = bytes.clone();
        let offset = bytes
            .windows(8)
            .position(|b| b == value.to_be_bytes())
            .unwrap();
        corrupt[offset..offset + 8].copy_from_slice(&invalid.to_be_bytes());
        let bad: MapView = ciborium::from_reader(corrupt.as_slice())?;
        let embedded = svg.replace(&STANDARD.encode(&bytes), &STANDARD.encode(&corrupt));
        assert!(MapView::from_cbor(&corrupt).is_err());
        assert!(MapView::from_svg(embedded.as_bytes()).is_err());
        assert!(bad.to_cbor().is_err());
        assert!(bad.render(ImageFormat::Svg, &options).is_err());
    }
    Ok(())
}

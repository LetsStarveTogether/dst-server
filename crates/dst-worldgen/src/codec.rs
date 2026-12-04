//! Portable map views. The native world reader owns the projection from game data.

use std::{borrow::Cow, collections::BTreeMap};

use anyhow::{Context, Result, ensure};
use ciborium::tag::Required;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser::Error as _};
use serde_json::Value;

use crate::{GridLayer, Layer, MAX_SAVE_BYTES, MapFields, MapView};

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
        for (name, layer) in &self.grids {
            if let Layer::Present(cells) = layer {
                ensure!(
                    cells.len() == self.tiles.len(),
                    "{} length does not match map dimensions",
                    name.as_str()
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
        let layers = BTreeMap::<GridLayer, Layer<Grid>>::deserialize(d)?;
        Ok(layers
            .into_iter()
            .map(|(k, layer)| {
                (
                    k,
                    match layer {
                        Layer::NotRequested => Layer::NotRequested,
                        Layer::Missing => Layer::Missing,
                        Layer::Present(Grid(v)) => Layer::Present(v),
                    },
                )
            })
            .collect())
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

pub(super) fn json_option<S: Serializer>(v: &Option<Value>, s: S) -> Result<S::Ok, S::Error> {
    v.as_ref().map(Json).serialize(s)
}

pub(super) fn json_layer<S: Serializer>(v: &Layer<Value>, s: S) -> Result<S::Ok, S::Error> {
    v.map_ref(Json).serialize(s)
}

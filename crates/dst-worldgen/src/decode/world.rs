//! Complete generation fields and the plain native world save format for build 763928.
mod projection;
use std::{borrow::Cow, collections::BTreeMap, fmt::Write};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};

use super::{GRID_HEADER, MAX_SAVE_BYTES, WorldKey as Key, decode_grid, lua, sections};

/// Numeric keys and string keys retain their Lua types, including in sparse arrays.
pub type WorldTable<'a> = BTreeMap<Key<'a>, WorldValue<'a>>;

/// A native literal. Grid fields store cells in the same row order as the game.
#[derive(Clone, Debug, PartialEq)]
pub enum WorldValue<'a> {
    Nil,
    Bool(bool),
    Number(f64),
    String(Cow<'a, str>),
    Table(WorldTable<'a>),
    Grid(Vec<u16>),
}

impl<'a> From<&'a str> for WorldValue<'a> {
    fn from(value: &'a str) -> Self {
        Self::String(Cow::Borrowed(value))
    }
}

impl From<String> for WorldValue<'_> {
    fn from(value: String) -> Self {
        Self::String(Cow::Owned(value))
    }
}

/// JSON arrays are dense Lua tables. Object keys keep their string type, including numeric spellings.
impl From<serde_json::Value> for WorldValue<'static> {
    fn from(value: serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Self::Nil,
            serde_json::Value::Bool(value) => Self::Bool(value),
            serde_json::Value::Number(value) => {
                Self::Number(value.as_f64().expect("JSON number fits a Lua number"))
            }
            serde_json::Value::String(value) => value.into(),
            serde_json::Value::Array(values) => Self::array(values.into_iter().map(Self::from)),
            serde_json::Value::Object(values) => Self::named(
                values
                    .into_iter()
                    .map(|(key, value)| (key, Self::from(value))),
            ),
        }
    }
}

impl<'a> WorldValue<'a> {
    /// Build a table of named fields without converting Lua numeric keys to strings.
    pub fn named<K: Into<Cow<'a, str>>>(fields: impl IntoIterator<Item = (K, Self)>) -> Self {
        Self::Table(
            fields
                .into_iter()
                .map(|(k, v)| (Key::Name(k.into()), v))
                .collect(),
        )
    }

    /// Build a dense, one-based table in gameplay order.
    pub fn array(values: impl IntoIterator<Item = Self>) -> Self {
        Self::Table((1..).zip(values).map(|(i, v)| (Key::Index(i), v)).collect())
    }

    pub(super) fn read(raw: &'a [u8]) -> Result<Self> {
        let mut budget = lua::MAX_VALUES;
        Self::parse(raw, &mut budget)
    }

    fn parse(raw: &'a [u8], budget: &mut usize) -> Result<Self> {
        *budget = budget
            .checked_sub(1)
            .context("native record exceeds the value limit")?;
        Ok(match raw {
            b"nil" => Self::Nil,
            b"true" => Self::Bool(true),
            b"false" => Self::Bool(false),
            [b'"' | b'\'', ..] => Self::String(lua::string(raw)?),
            [b'{', ..] => {
                let mut entries = BTreeMap::new();
                lua::table(raw, |key, raw| {
                    ensure!(
                        entries.insert(key, Self::parse(raw, budget)?).is_none(),
                        "duplicate Lua key"
                    );
                    Ok(())
                })?;
                Self::Table(entries)
            }
            _ => Self::Number(lua::number(raw)?),
        })
    }
}

/// Initial fields for one shard. The four native map rasters contain unpacked u16 cells.
/// Records retain the original session, entity ordering, IDs and references.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GeneratedWorld<'a> {
    pub fields: BTreeMap<String, WorldValue<'a>>,
    pub entities: BTreeMap<String, WorldValue<'a>>,
}

const GRIDS: [&str; 4] = ["tiles", "tiledata", "nav", "nodeidtilemap"];

fn key(name: &'static str) -> Key<'static> {
    Key::Name(Cow::Borrowed(name))
}

fn map_dimensions(map: &WorldTable<'_>) -> Result<[u32; 2]> {
    let dimension = |name| {
        let Some(WorldValue::Number(value)) = map.get(&key(name)) else {
            bail!("missing map.{name} dimension")
        };
        ensure!(
            *value > 0.0 && *value <= u32::MAX as f64 && value.fract() == 0.0,
            "invalid map.{name}"
        );
        Ok(*value as u32)
    };
    Ok([dimension("width")?, dimension("height")?])
}

fn map_cells(map: &WorldTable<'_>) -> Result<usize> {
    let [width, height] = map_dimensions(map)?;
    let cells = (width as usize)
        .checked_mul(height as usize)
        .context("grid dimensions overflow")?;
    ensure!(
        cells <= (MAX_SAVE_BYTES - GRID_HEADER.len()) / 2,
        "map exceeds native file limit"
    );
    Ok(cells)
}

impl<'a> GeneratedWorld<'a> {
    /// Decode every generation record as data without executing Lua expressions.
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self> {
        let records = sections(bytes, None)?;
        let read = |(name, raw): (String, &'a [u8])| {
            let value =
                WorldValue::read(raw).with_context(|| format!("read generated record {name}"))?;
            Ok((name, value))
        };
        let mut fields = records
            .groups
            .into_iter()
            .map(read)
            .collect::<Result<BTreeMap<_, _>>>()?;
        let Some(WorldValue::Table(map)) = fields.get_mut("map") else {
            bail!("missing native map table")
        };
        let cells = map_cells(map)?;
        for name in GRIDS {
            if let Some(value) = map.get_mut(&key(name)) {
                let WorldValue::String(encoded) = value else {
                    bail!("expected encoded map.{name}")
                };
                *value = WorldValue::Grid(
                    decode_grid(encoded.as_bytes(), cells)
                        .with_context(|| format!("decode map.{name}"))?,
                );
            }
        }
        let entities = records
            .entities
            .context("missing native entity table")?
            .into_iter()
            .map(read)
            .collect::<Result<_>>()?;
        let world = Self { fields, entities };
        world.validate()?;
        Ok(world)
    }

    fn validate(&self) -> Result<()> {
        Self::validate_fields(&self.fields)?;
        self.validate_entities()
    }

    pub(crate) fn validate_fields(fields: &BTreeMap<String, WorldValue<'a>>) -> Result<()> {
        ensure!(
            !fields.contains_key("ents"),
            "store prefab groups in entities"
        );
        let Some(WorldValue::Table(map)) = fields.get("map") else {
            bail!("missing native map table")
        };
        let cells = map_cells(map)?;
        ensure!(
            matches!(map.get(&key("prefab")), Some(WorldValue::String(name)) if !name.is_empty()),
            "missing map.prefab"
        );
        ensure!(
            matches!(map.get(&key("topology")), Some(WorldValue::Table(topology)) if matches!(topology.get(&key("ids")),Some(WorldValue::Table(_)))),
            "missing map.topology.ids"
        );
        ensure!(map.contains_key(&key("tiles")), "missing map.tiles");
        for name in GRIDS {
            if let Some(value) = map.get(&key(name)) {
                ensure!(
                    matches!(value, WorldValue::Grid(values) if values.len() == cells),
                    "map.{name} must contain {cells} u16 cells"
                );
            }
        }
        let Some(WorldValue::Table(meta)) = fields.get("meta") else {
            bail!("missing native meta table")
        };
        ensure!(
            matches!(meta.get(&key("session_identifier")), Some(WorldValue::String(id)) if id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())),
            "missing or invalid meta.session_identifier"
        );
        ensure!(
            matches!(fields.get("world_network"), Some(WorldValue::Table(_))),
            "missing world_network"
        );
        Ok(())
    }

    fn validate_entities(&self) -> Result<()> {
        ensure!(
            self.entities
                .iter()
                .all(|(name, value)| !name.is_empty() && matches!(value, WorldValue::Table(_))),
            "expected named prefab tables"
        );
        Ok(())
    }

    /// Serialize the fields using Klei's function-per-record envelope and NUL terminator.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut out =
            String::with_capacity(estimate_fields_bytes(&self.fields) + self.entities.len() * 256);
        out.push_str("local savedata = {}\nlocal tablefunctions = {}\n");
        for (name, value) in &self.fields {
            write_record(&mut out, name, value, false)?;
        }
        out.push_str("savedata[\"ents\"] = {}\n");
        for (name, value) in &self.entities {
            write_record(&mut out, name, value, true)?;
        }
        out.push_str("return savedata\n\0");
        ensure!(
            out.len() <= MAX_SAVE_BYTES,
            "native world exceeds the byte limit"
        );
        Ok(out.into_bytes())
    }
}

// Base64 encoding of the 9-byte GRID_HEADER ("VRSN\0\x01\0\0\0"). Since 9 is a multiple of 3,
// base64 encoding the header and the raw u16 bytes separately is byte-for-byte identical.
const GRID_HEADER_B64: &str = "VlJTTgABAAAA";

pub(crate) fn estimate_fields_bytes(fields: &BTreeMap<String, WorldValue<'_>>) -> usize {
    let grid_bytes = fields
        .get("map")
        .and_then(|v| match v {
            WorldValue::Table(map) => Some(map),
            _ => None,
        })
        .map_or(0, |map| {
            GRIDS
                .iter()
                .filter_map(|name| match map.get(&key(name)) {
                    Some(WorldValue::Grid(g)) => {
                        Some((g.len() * 2 + GRID_HEADER.len()).div_ceil(3) * 4 + 32)
                    }
                    _ => None,
                })
                .sum::<usize>()
        });
    (grid_bytes + 512 * 1024).min(MAX_SAVE_BYTES)
}

#[inline]
pub(crate) fn quoted(out: &mut String, text: &str) -> Result<()> {
    if text
        .bytes()
        .all(|b| b >= 32 && b != b'"' && b != b'\\' && b != 127)
    {
        ensure!(
            text.len().saturating_add(2) <= MAX_SAVE_BYTES.saturating_sub(out.len()),
            "native world exceeds the byte limit"
        );
        out.push('"');
        out.push_str(text);
        out.push('"');
        return Ok(());
    }
    let escaped_len = text
        .bytes()
        .map(|b| match b {
            b'\\' | b'"' => 2,
            0..=31 | 127 => 4,
            _ => 1,
        })
        .sum::<usize>();
    ensure!(
        escaped_len.saturating_add(2) <= MAX_SAVE_BYTES.saturating_sub(out.len()),
        "native world exceeds the byte limit"
    );
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\0'..='\u{1f}' | '\u{7f}' => write!(out, "\\{:03}", ch as u32)?,
            _ => out.push(ch),
        }
    }
    out.push('"');
    Ok(())
}

#[inline]
fn push_u64(out: &mut String, mut value: u64) {
    let mut buf = [0_u8; 20];
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    // SAFETY: `buf[pos..]` contains only ASCII digits.
    out.push_str(unsafe { std::str::from_utf8_unchecked(&buf[pos..]) });
}

#[inline]
fn push_i64(out: &mut String, value: i64) {
    if value < 0 {
        out.push('-');
        push_u64(out, value.unsigned_abs());
    } else {
        push_u64(out, value as u64);
    }
}

#[inline]
pub(crate) fn write_number(out: &mut String, n: f64) -> Result<()> {
    ensure!(n.is_finite(), "native numbers must be finite");
    let integer = n as i32;
    if integer != 0 && f64::from(integer) == n {
        push_i64(out, i64::from(integer));
        return Ok(());
    }
    if n == 0.0 {
        out.push_str(if n.is_sign_negative() { "-0" } else { "0" });
        return Ok(());
    }
    // Entity coordinates and topology centroids are exact integer hundredths; formatting directly
    // produces the exact shortest decimal representation emitted by f64::Display.
    if n.abs() < 1e9 {
        let scaled = (n * 100.0).round();
        if scaled / 100.0 == n {
            let mut mag = scaled.abs() as u64;
            if n.is_sign_negative() {
                out.push('-');
            }
            let frac = (mag % 100) as u8;
            mag /= 100;
            push_u64(out, mag);
            if frac != 0 {
                out.push('.');
                out.push((b'0' + frac / 10) as char);
                let ones = frac % 10;
                if ones != 0 {
                    out.push((b'0' + ones) as char);
                }
            }
            return Ok(());
        }
    }
    write!(out, "{n}")?;
    Ok(())
}

pub(crate) fn write_record_prefix(out: &mut String, name: &str) -> Result<()> {
    out.push_str("tablefunctions[");
    quoted_with_suffix(out, name, "_fn")?;
    out.push_str("] = function()\nreturn ");
    Ok(())
}

pub(crate) fn write_record_suffix(out: &mut String, name: &str, entity: bool) -> Result<()> {
    out.push_str("\nend\nsavedata");
    if entity {
        out.push_str("[\"ents\"]");
    }
    out.push('[');
    quoted(out, name)?;
    out.push_str("] = tablefunctions[");
    quoted_with_suffix(out, name, "_fn")?;
    out.push_str("]()\n");
    Ok(())
}

#[inline]
fn quoted_with_suffix(out: &mut String, text: &str, suffix: &str) -> Result<()> {
    if text
        .bytes()
        .all(|b| b >= 32 && b != b'"' && b != b'\\' && b != 127)
    {
        ensure!(
            text.len().saturating_add(suffix.len()).saturating_add(2)
                <= MAX_SAVE_BYTES.saturating_sub(out.len()),
            "native world exceeds the byte limit"
        );
        out.push('"');
        out.push_str(text);
        out.push_str(suffix);
        out.push('"');
        return Ok(());
    }
    let full = format!("{text}{suffix}");
    quoted(out, &full)
}

pub(crate) fn write_record(
    out: &mut String,
    name: &str,
    value: &WorldValue<'_>,
    entity: bool,
) -> Result<()> {
    write_record_prefix(out, name)?;
    let mut budget = lua::MAX_VALUES;
    write_value(out, value, 0, &mut budget)?;
    write_record_suffix(out, name, entity)
}

pub(crate) fn write_value(
    out: &mut String,
    value: &WorldValue<'_>,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    use WorldValue::*;
    *budget = budget
        .checked_sub(1)
        .context("native record exceeds the value limit")?;
    match value {
        Nil => out.push_str("nil"),
        Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Number(n) => write_number(out, *n)?,
        String(text) => quoted(out, text)?,
        Grid(values) => {
            let raw_len = values
                .len()
                .checked_mul(2)
                .and_then(|n| n.checked_add(GRID_HEADER.len()))
                .context("native grid exceeds the file limit")?;
            ensure!(
                raw_len <= MAX_SAVE_BYTES
                    && raw_len.div_ceil(3) * 4 + 2 <= MAX_SAVE_BYTES.saturating_sub(out.len()),
                "native grid exceeds the file limit"
            );
            debug_assert_eq!(STANDARD.encode(GRID_HEADER), GRID_HEADER_B64);
            out.push('"');
            out.push_str(GRID_HEADER_B64);
            STANDARD.encode_string(&*crate::grid_bytes(values), out);
            out.push('"');
        }
        Table(entries) => {
            ensure!(depth < lua::MAX_DEPTH, "native table nesting is too deep");
            out.push('{');
            let mut implicit = 1;
            for (i, (key, value)) in entries.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                match key {
                    Key::Name(name) => {
                        out.push('[');
                        quoted(out, name)?;
                        out.push_str("]=");
                    }
                    Key::Index(n) if *n == implicit => {
                        implicit += 1;
                    }
                    Key::Index(n) => {
                        out.push('[');
                        push_i64(out, *n);
                        out.push_str("]=");
                    }
                }
                write_value(out, value, depth + 1, budget)?;
            }
            out.push('}');
        }
    }
    ensure!(
        out.len() <= MAX_SAVE_BYTES,
        "native world exceeds the byte limit"
    );
    Ok(())
}

pub(crate) fn write_json_value(
    out: &mut String,
    value: &serde_json::Value,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    *budget = budget
        .checked_sub(1)
        .context("native record exceeds the value limit")?;
    match value {
        serde_json::Value::Null => out.push_str("nil"),
        serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        serde_json::Value::Number(n) => {
            let v = n.as_f64().expect("finite native field");
            let rounded = if (v.abs() < 1e12 && (v * 100.0).round() / 100.0 == v)
                || (v.abs() < 1e14 && v.fract() == 0.0)
            {
                v
            } else {
                format!("{v:.13e}").parse().expect("finite native field")
            };
            write_number(out, rounded)?;
        }
        serde_json::Value::String(text) => quoted(out, text)?,
        serde_json::Value::Array(values) => {
            ensure!(depth < lua::MAX_DEPTH, "native table nesting is too deep");
            out.push('{');
            for (i, v) in values.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                write_json_value(out, v, depth + 1, budget)?;
            }
            out.push('}');
        }
        serde_json::Value::Object(fields) => {
            ensure!(depth < lua::MAX_DEPTH, "native table nesting is too deep");
            out.push('{');
            for (i, (k, v)) in fields.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push('[');
                quoted(out, k)?;
                out.push_str("]=");
                write_json_value(out, v, depth + 1, budget)?;
            }
            out.push('}');
        }
    }
    ensure!(
        out.len() <= MAX_SAVE_BYTES,
        "native world exceeds the byte limit"
    );
    Ok(())
}

pub(crate) const MAX_RECORD_VALUES: usize = lua::MAX_VALUES;

#[cfg(test)]
mod number_tests {
    use super::*;

    #[test]
    fn fast_number_formatting_matches_display() {
        let mut cases = vec![
            0.0,
            -0.0,
            1.0,
            -1.0,
            0.05,
            -0.05,
            0.1,
            -0.1,
            123.45,
            -987.6,
            1e9,
            -1e9,
            1e14,
            1e-7,
            f64::from(i32::MAX),
            f64::from(i32::MIN),
            std::f64::consts::PI,
        ];
        for k in -20_000..=20_000 {
            cases.push(f64::from(k) / 100.0);
        }
        for n in cases {
            let mut got = String::new();
            write_number(&mut got, n).unwrap();
            let integer = n as i32;
            let expected = if integer != 0 && f64::from(integer) == n {
                format!("{integer}")
            } else {
                format!("{n}")
            };
            assert_eq!(got, expected, "mismatch for {n:?} ({:016x})", n.to_bits());
        }
    }
}

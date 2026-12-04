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

    fn validate_fields(fields: &BTreeMap<String, WorldValue<'a>>) -> Result<()> {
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
        let mut out = String::from("local savedata = {}\nlocal tablefunctions = {}\n");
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

fn quoted(out: &mut String, text: &str) -> Result<()> {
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

fn write_record(out: &mut String, name: &str, value: &WorldValue<'_>, entity: bool) -> Result<()> {
    let function = format!("{name}_fn");
    out.push_str("tablefunctions[");
    quoted(out, &function)?;
    out.push_str("] = function()\nreturn ");
    let mut budget = lua::MAX_VALUES;
    write_value(out, value, 0, &mut budget)?;
    out.push_str("\nend\nsavedata");
    if entity {
        out.push_str("[\"ents\"]");
    }
    out.push('[');
    quoted(out, name)?;
    out.push_str("] = tablefunctions[");
    quoted(out, &function)?;
    out.push_str("]()\n");
    Ok(())
}

fn write_value(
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
        Number(n) => {
            ensure!(n.is_finite(), "native numbers must be finite");
            let integer = *n as i32;
            if integer != 0 && f64::from(integer) == *n {
                write!(out, "{integer}")?;
            } else {
                write!(out, "{n}")?;
            }
        }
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
            let mut bytes = Vec::with_capacity(raw_len);
            bytes.extend_from_slice(GRID_HEADER);
            bytes.extend_from_slice(&crate::grid_bytes(values));
            out.push('"');
            STANDARD.encode_string(bytes, out);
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
                        write!(out, "[{n}]=")?;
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

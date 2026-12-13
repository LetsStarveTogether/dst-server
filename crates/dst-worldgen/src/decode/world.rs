//! Complete generation fields and the plain native world save format.
use std::{borrow::Cow, collections::BTreeMap, fmt::Write};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value};

use super::{
    GRID_HEADER, GRID_HEADER_B64, MAX_SAVE_BYTES, WorldKey as Key, decode_grid, lua, sections,
};

/// Numeric keys and string keys retain their Lua types, including in sparse arrays.
pub type WorldTable<'a> = BTreeMap<Key<'a>, WorldValue<'a>>;

/// A native literal. Grid fields store cells in the same row order as the game.
#[derive(Clone, Debug, PartialEq)]
pub enum WorldValue<'a> {
    Nil,
    Bool(bool),
    Number(f64),
    /// Numbers outside f64 precision. Native records accept only exact i64 or u64 literals here.
    ExactNumber(serde_json::Number),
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
                // Preserve unsupported JSON literals until projection or writing can report an error.
                lua::number(value.as_str().as_bytes()).unwrap_or(Self::ExactNumber(value))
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

    pub(super) fn read(raw: &'a [u8], budget: &mut usize) -> Result<Self> {
        Ok(match raw {
            b"nil" => Self::Nil,
            b"true" => Self::Bool(true),
            b"false" => Self::Bool(false),
            [b'"' | b'\'', ..] => Self::String(lua::string(raw)?),
            [b'{', ..] => {
                let mut entries = BTreeMap::new();
                lua::projected(raw, budget, |key, raw, budget| {
                    ensure!(
                        entries.insert(key, Self::read(raw, budget)?).is_none(),
                        "duplicate Lua key"
                    );
                    Ok(())
                })?;
                Self::Table(entries)
            }
            _ => lua::number(raw)?,
        })
    }

    pub(crate) fn json_table(self) -> Result<Value> {
        ensure!(matches!(self, Self::Table(_)), "expected a Lua table");
        self.json()
    }

    /// Convert a scalar or table to JSON. Grids and ambiguous numeric and string keys are rejected.
    pub fn json(self) -> Result<Value> {
        Ok(match self {
            Self::Nil => Value::Null,
            Self::Bool(b) => b.into(),
            Self::Number(n) => lua_number(n)?,
            Self::ExactNumber(_) => self.integer::<i128>()?.into(),
            Self::String(s) => s.into_owned().into(),
            Self::Table(table) => {
                if !table.is_empty() && table.keys().zip(1..).all(|(k, i)| *k == Key::Index(i)) {
                    Value::Array(table.into_values().map(Self::json).collect::<Result<_>>()?)
                } else {
                    let mut object = Map::new();
                    for (key, val) in table {
                        let name = match key {
                            Key::Name(name) => name.into_owned(),
                            Key::Index(i) => i.to_string(),
                        };
                        ensure!(
                            object.insert(name, val.json()?).is_none(),
                            "ambiguous numeric and string keys"
                        );
                    }
                    Value::Object(object)
                }
            }
            Self::Grid(_) => bail!("expected a Lua scalar or table"),
        })
    }

    pub(super) fn as_f64(&self) -> Result<f64> {
        if let Self::Number(n) = *self {
            ensure!(n.is_finite(), "expected a finite number");
            return Ok(n);
        }
        let integer = self.integer::<i128>()?;
        ensure!(
            integer as f64 as i128 == integer,
            "integer loses precision as f64"
        );
        Ok(integer as f64)
    }

    pub(super) fn integer<T: TryFrom<i128>>(&self) -> Result<T> {
        let n = match self {
            Self::ExactNumber(n) => n
                .as_i64()
                .map(i128::from)
                .or_else(|| n.as_u64().map(i128::from))
                .context("expected an exact 64-bit integer")?,
            // Generated floats already have a definite value. Lua text is checked before conversion.
            Self::Number(n)
                if n.fract() == 0.0 && (i64::MIN as f64..u64::MAX as f64).contains(n) =>
            {
                *n as i128
            }
            _ => bail!("expected an exact integer"),
        };
        T::try_from(n).ok().context("integer out of range")
    }

    fn write_numeric(&self, out: &mut String) -> Result<()> {
        if let Self::Number(n) = *self
            && n.abs() <= lua::MAX_SAFE_INTEGER
        {
            write_number(out, n)?;
        } else {
            write!(out, "{}", self.integer::<i128>()?)?;
        }
        Ok(())
    }

    pub(super) fn dimension(&self, name: &str) -> Result<u32> {
        let value = self
            .integer()
            .with_context(|| format!("invalid map.{name}"))?;
        ensure!(value > 0, "map.{name} must be positive");
        Ok(value)
    }
}

/// Initial fields for one shard. The four native map rasters contain unpacked u16 cells.
/// Records retain the original session, entity indices within each prefab, IDs and references.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GeneratedWorld<'a> {
    pub fields: BTreeMap<String, WorldValue<'a>>,
    pub entities: BTreeMap<String, WorldValue<'a>>,
}

const GRIDS: [&str; 4] = ["tiles", "tiledata", "nav", "nodeidtilemap"];

pub(super) fn key(name: &'static str) -> Key<'static> {
    Key::Name(Cow::Borrowed(name))
}

fn map_cells(map: &WorldTable<'_>) -> Result<usize> {
    let dimension = |name| {
        map.get(&key(name))
            .with_context(|| format!("missing map.{name} dimension"))?
            .dimension(name)
    };
    let cells = (dimension("width")? as usize)
        .checked_mul(dimension("height")? as usize)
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
        Self::read(bytes, lua::MAX_VALUES, false)
    }

    /// Read a newly generated snapshot for publication, including game load prerequisites.
    pub fn from_snapshot(bytes: &'a [u8]) -> Result<Self> {
        Self::read(bytes, lua::MAX_VALUES, true)
    }

    pub(super) fn read(bytes: &'a [u8], mut budget: usize, snapshot: bool) -> Result<Self> {
        let records = sections(bytes, None, &mut budget).context("read native world envelope")?;
        if snapshot {
            // The full read below charges every value, including those examined here.
            super::check_load(&records, budget, None)?.context("missing meta.saveversion")?;
        }
        let mut read = |(name, raw): (String, &'a [u8])| {
            let value = WorldValue::read(raw, &mut budget)
                .with_context(|| format!("read generated record {name}"))?;
            Ok((name, value))
        };
        let mut fields = records
            .groups
            .into_iter()
            .map(&mut read)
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

    /// Estimate the native buffer size while validating the grids and entity groups.
    fn validate(&self) -> Result<usize> {
        let fields = &self.fields;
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
        let mut grid_bytes = 0;
        for name in GRIDS {
            if let Some(value) = map.get(&key(name)) {
                ensure!(
                    matches!(value, WorldValue::Grid(values) if values.len() == cells),
                    "map.{name} must contain {cells} u16 cells"
                );
                grid_bytes += (cells * 2 + GRID_HEADER.len()).div_ceil(3) * 4 + 32;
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
        let mut entity_count = 0_usize;
        for (name, group) in &self.entities {
            let WorldValue::Table(entries) = group else {
                bail!("expected named prefab tables")
            };
            ensure!(!name.is_empty(), "expected named prefab tables");
            entity_count += entries.len();
        }
        let metadata = grid_bytes.clamp(1024, 512 * 1024);
        Ok((grid_bytes + metadata)
            .saturating_add(entity_count.saturating_mul(48))
            .min(MAX_SAVE_BYTES))
    }

    /// Serialize the fields using Klei's function-per-record envelope and NUL terminator.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut writer = RecordWriter::new(self.validate()?);
        for (name, value) in &self.fields {
            writer.record(name, |out, budget| write_value(out, value, 0, budget))?;
        }
        writer.entities();
        for (name, value) in &self.entities {
            writer.record(name, |out, budget| write_value(out, value, 0, budget))?;
        }
        writer.finish()
    }
}

#[inline]
pub(crate) fn quoted(out: &mut String, text: &str) -> Result<()> {
    quoted_with_affixes(out, "", text, "")
}

#[inline]
fn quoted_with_affixes(
    out: &mut String,
    prefix: &'static str,
    text: &str,
    suffix: &'static str,
) -> Result<()> {
    let room = MAX_SAVE_BYTES.saturating_sub(out.len());
    let extra = 2 + prefix.len() + suffix.len();
    if text
        .bytes()
        .all(|b| b >= 32 && b != b'"' && b != b'\\' && b != 127)
    {
        ensure!(
            text.len().saturating_add(extra) <= room,
            "native world exceeds the byte limit"
        );
        out.push('"');
        out.push_str(prefix);
        out.push_str(text);
        out.push_str(suffix);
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
        escaped_len.saturating_add(extra) <= room,
        "native world exceeds the byte limit"
    );
    out.push('"');
    out.push_str(prefix);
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
    out.push_str(suffix);
    out.push('"');
    Ok(())
}

#[inline]
pub(crate) fn take_budget(budget: &mut usize, n: usize) -> Result<()> {
    *budget = budget
        .checked_sub(n)
        .context("native record exceeds the value limit")?;
    Ok(())
}

#[inline]
fn exact_hundredths(value: f64) -> Option<u32> {
    let mag = value.abs();
    let scaled = (mag * 100.0 + 0.5) as u32;
    (f64::from(scaled) / 100.0 == mag).then_some(scaled)
}

// Lua 5.1 writes nonintegral generation fields to its DataDumper records at 14 significant digits.
#[inline]
pub(crate) fn saved_f64(value: f64) -> f64 {
    if exact_hundredths(value).is_some() || (value.abs() < 1e14 && value.fract() == 0.0) {
        value
    } else {
        format!("{value:.13e}").parse().expect("formatted number")
    }
}

pub(crate) fn write_saved_f64(out: &mut String, value: f64) -> Result<()> {
    WorldValue::Number(saved_f64(value)).write_numeric(out)
}

pub(crate) fn write_grid_unchecked(out: &mut String, values: &[u16]) -> Result<()> {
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
    STANDARD.encode_string(crate::grid_bytes(values), out);
    out.push('"');
    Ok(())
}

#[inline]
pub(crate) fn write_number(out: &mut String, n: f64) -> Result<()> {
    ensure!(n.is_finite(), "native numbers must be finite");
    write!(out, "{n}")?;
    Ok(())
}

/// Shared native envelope and value limit across all world and prefab records.
pub(crate) struct RecordWriter {
    out: String,
    remaining: usize,
    entities: bool,
}

impl RecordWriter {
    pub(crate) fn new(capacity: usize) -> Self {
        let mut out = String::with_capacity(capacity.min(MAX_SAVE_BYTES));
        out.push_str("local savedata = {}\nlocal tablefunctions = {}\n");
        Self {
            out,
            remaining: MAX_WORLD_VALUES,
            entities: false,
        }
    }

    pub(crate) fn entities(&mut self) {
        self.out.push_str("savedata[\"ents\"] = {}\n");
        self.entities = true;
    }

    pub(crate) fn record(
        &mut self,
        name: &str,
        write: impl FnOnce(&mut String, &mut usize) -> Result<()>,
    ) -> Result<()> {
        let out = &mut self.out;
        let prefix = if self.entities { "ents_" } else { "" };
        out.push_str("tablefunctions[");
        quoted_with_affixes(out, prefix, name, "_fn")?;
        out.push_str("] = function()\nreturn ");
        write(out, &mut self.remaining).with_context(|| format!("write native record {name}"))?;
        out.push_str("\nend\nsavedata");
        if self.entities {
            out.push_str("[\"ents\"]");
        }
        out.push('[');
        quoted(out, name)?;
        out.push_str("] = tablefunctions[");
        quoted_with_affixes(out, prefix, name, "_fn")?;
        out.push_str("]()\n");
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<Vec<u8>> {
        self.out.push_str("return savedata\n\0");
        ensure!(
            self.out.len() <= MAX_SAVE_BYTES,
            "native world exceeds the byte limit"
        );
        Ok(self.out.into_bytes())
    }
}

pub(crate) fn write_value(
    out: &mut String,
    value: &WorldValue<'_>,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    use WorldValue::*;
    take_budget(budget, 1)?;
    match value {
        Nil => out.push_str("nil"),
        Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Number(_) | ExactNumber(_) => value.write_numeric(out)?,
        String(text) => quoted(out, text)?,
        Grid(values) => write_grid_unchecked(out, values)?,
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

// Native saves omit the decimal point on integers.
pub(crate) fn lua_number(n: f64) -> Result<serde_json::Value> {
    if n.fract() != 0.0 {
        ensure!(n.is_finite(), "expected a finite Lua number");
        Ok(n.into())
    } else if (i64::MIN as f64..i64::MAX as f64).contains(&n) {
        Ok((n as i64).into())
    } else {
        Ok(WorldValue::Number(n).integer::<i128>()?.into())
    }
}

pub(crate) fn json_u64(value: &serde_json::Value) -> Result<u64> {
    let n = value.as_number().context("expected a number")?;
    lua::number(n.as_str().as_bytes())?.integer()
}

pub(crate) fn write_json_value(
    out: &mut String,
    value: &serde_json::Value,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    write_json_value_inner::<true>(out, value, depth, budget)
}

pub(crate) fn write_json_value_raw(
    out: &mut String,
    value: &serde_json::Value,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    write_json_value_inner::<false>(out, value, depth, budget)
}

fn write_json_value_inner<const ROUND: bool>(
    out: &mut String,
    value: &serde_json::Value,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    take_budget(budget, 1)?;
    match value {
        serde_json::Value::Null => out.push_str("nil"),
        serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        serde_json::Value::Number(n) => match lua::number(n.as_str().as_bytes())? {
            WorldValue::Number(n) if ROUND && n.fract() != 0.0 => write_saved_f64(out, n)?,
            number => number.write_numeric(out)?,
        },
        serde_json::Value::String(text) => quoted(out, text)?,
        serde_json::Value::Array(values) => {
            ensure!(depth < lua::MAX_DEPTH, "native table nesting is too deep");
            out.push('{');
            for (i, v) in values.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                write_json_value_inner::<ROUND>(out, v, depth + 1, budget)?;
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
                write_json_value_inner::<ROUND>(out, v, depth + 1, budget)?;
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

pub(crate) const MAX_WORLD_VALUES: usize = lua::MAX_VALUES;

#[cfg(test)]
mod number_tests {
    use super::*;

    #[test]
    fn prefab_records_share_the_world_limit() -> Result<()> {
        let mut writer = RecordWriter::new(0);
        writer.remaining = 3;
        let write = |out: &mut String, budget: &mut usize| {
            write_value(out, &WorldValue::array([WorldValue::Bool(true)]), 0, budget)
        };
        writer.record("map", write)?;
        writer.entities();
        let error = writer.record("wormhole", write).unwrap_err();
        assert!(format!("{error:#}").contains("value limit"));
        Ok(())
    }

    #[test]
    fn raw_json_and_native_records_agree_on_wide_integers() -> Result<()> {
        let numbers = serde_json::json!([i64::MIN, u64::MAX, 9007199254740993_u64, 0.125]);
        let mut direct = String::new();
        let mut record = String::new();
        let mut budget = MAX_WORLD_VALUES;
        write_json_value_raw(&mut direct, &numbers, 0, &mut budget)?;
        write_value(
            &mut record,
            &WorldValue::from(numbers.clone()),
            0,
            &mut budget,
        )?;
        assert_eq!(direct, record);
        assert_eq!(lua::json(direct.as_bytes())?, numbers);
        for invalid in [
            "18446744073709551616",
            "1e9999",
            "1e-9999",
            "9007199254740993e0",
        ] {
            let value = serde_json::from_str(invalid)?;
            assert!(write_json_value_raw(&mut direct, &value, 0, &mut budget).is_err());
            assert!(write_value(&mut record, &value.into(), 0, &mut budget).is_err());
        }
        Ok(())
    }

    #[test]
    fn integral_floats_keep_their_value_when_saved_as_decimal_integers() -> Result<()> {
        let n = WorldValue::Number(1e19_f64.next_up());
        let mut text = String::new();
        n.write_numeric(&mut text)?;
        assert_eq!(text, "10000000000000002048");
        assert_eq!(lua::json(text.as_bytes())?, n.json()?);
        assert!(
            WorldValue::Number(2.0_f64.powi(64))
                .write_numeric(&mut text)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn saved_numbers_match_lua_precision_and_integer_limits() -> Result<()> {
        for (value, expected) in [
            (-0.0, "-0"),
            (0.07, "0.07"),
            (std::f64::consts::PI, "3.1415926535898"),
            (0.999999999999999, "1"),
            (-1e-20, "-0.00000000000000000001"),
            (1.2345678901234e14, "123456789012340"),
        ] {
            let mut out = String::new();
            write_saved_f64(&mut out, value)?;
            assert_eq!(out, expected);
        }
        for value in [1e25, f64::INFINITY, f64::NAN] {
            assert!(write_saved_f64(&mut String::new(), value).is_err());
        }
        Ok(())
    }
}

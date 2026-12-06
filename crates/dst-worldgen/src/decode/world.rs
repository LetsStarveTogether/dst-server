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
    quoted_with_suffix(out, text, "")
}

#[inline]
fn quoted_with_suffix(out: &mut String, text: &str, suffix: &'static str) -> Result<()> {
    let room = MAX_SAVE_BYTES.saturating_sub(out.len());
    if text
        .bytes()
        .all(|b| b >= 32 && b != b'"' && b != b'\\' && b != 127)
    {
        ensure!(
            text.len().saturating_add(2 + suffix.len()) <= room,
            "native world exceeds the byte limit"
        );
        out.push('"');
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
        escaped_len.saturating_add(2 + suffix.len()) <= room,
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
    out.push_str(suffix);
    out.push('"');
    Ok(())
}

#[inline]
pub(crate) fn push_u64(out: &mut String, mut value: u64) {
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
pub(crate) fn push_i64(out: &mut String, value: i64) {
    if value < 0 {
        out.push('-');
        push_u64(out, value.unsigned_abs());
    } else {
        push_u64(out, value as u64);
    }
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

struct StackBuf {
    buf: [u8; 32],
    len: usize,
}

impl StackBuf {
    fn format_sci14(value: f64) -> std::result::Result<Self, std::fmt::Error> {
        let mut tmp = Self {
            buf: [0; 32],
            len: 0,
        };
        write!(&mut tmp, "{value:.13e}")?;
        Ok(tmp)
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl Write for StackBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len + bytes.len();
        if end > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

// Lua 5.1 writes nonintegral generation fields to its DataDumper records at 14 significant digits.
#[inline]
pub(crate) fn saved_f64(value: f64) -> f64 {
    if exact_hundredths(value).is_some() || (value.abs() < 1e14 && value.fract() == 0.0) {
        value
    } else {
        let tmp = StackBuf::format_sci14(value).expect("finite native field");
        std::str::from_utf8(tmp.as_bytes())
            .expect("ascii scientific")
            .parse()
            .expect("finite native field")
    }
}

#[inline]
pub(crate) fn write_saved_f64(out: &mut String, value: f64) -> Result<()> {
    write_decimal::<true>(out, value)
}

#[inline(never)]
fn write_saved_f64_14(out: &mut String, value: f64) -> Result<()> {
    let tmp = StackBuf::format_sci14(value)?;
    let bytes = tmp.as_bytes();
    let (neg, rest) = match bytes.strip_prefix(b"-") {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    if let Some(e_pos) = rest.iter().position(|&b| b == b'e')
        && e_pos == 15
        && rest[1] == b'.'
        && let Ok(exp_str) = std::str::from_utf8(&rest[e_pos + 1..])
        && let Ok(exp) = exp_str.parse::<i32>()
        // Larger decimals can round to a different integer when read back as a Lua double.
        && (-20..=14).contains(&exp)
    {
        let mut digits = [0_u8; 14];
        digits[0] = rest[0];
        digits[1..14].copy_from_slice(&rest[2..15]);
        let mut sig = 14usize;
        while sig > 1 && digits[sig - 1] == b'0' {
            sig -= 1;
        }
        if neg {
            out.push('-');
        }
        let sig_str = std::str::from_utf8(&digits[..sig]).expect("ascii digits");
        if exp >= 0 {
            let int_digits = exp as usize + 1;
            if sig <= int_digits {
                out.push_str(sig_str);
                for _ in sig..int_digits {
                    out.push('0');
                }
            } else {
                out.push_str(&sig_str[..int_digits]);
                out.push('.');
                out.push_str(&sig_str[int_digits..]);
            }
        } else {
            out.push_str("0.");
            for _ in 0..(-exp - 1) as usize {
                out.push('0');
            }
            out.push_str(sig_str);
        }
        return Ok(());
    }
    let text = std::str::from_utf8(bytes)?;
    let rounded: f64 = text.parse().context("finite native field")?;
    WorldValue::Number(rounded).write_numeric(out)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn encode_base64_avx2(bytes: &[u8], out: &mut String) {
    use std::arch::x86_64::*;

    let len = bytes.len();
    let full_blocks = len.saturating_sub(4) / 24;
    if full_blocks == 0 {
        STANDARD.encode_string(bytes, out);
        return;
    }

    let shuf = _mm256_setr_epi8(
        1, 0, 2, 1, 4, 3, 5, 4, 7, 6, 8, 7, 10, 9, 11, 10, 1, 0, 2, 1, 4, 3, 5, 4, 7, 6, 8, 7, 10,
        9, 11, 10,
    );
    let mask0 = _mm256_set1_epi32(0x0fc0_fc00_u32 as i32);
    let mul0 = _mm256_set1_epi32(0x0400_0040_u32 as i32);
    let mask1 = _mm256_set1_epi32(0x003f_03f0_u32 as i32);
    let mul1 = _mm256_set1_epi32(0x0100_0010_u32 as i32);
    let sub51 = _mm256_set1_epi8(51);
    let cmp26 = _mm256_set1_epi8(26);
    let idx13 = _mm256_set1_epi8(13);
    let lut = _mm256_setr_epi8(
        71, -4, -4, -4, -4, -4, -4, -4, -4, -4, -4, -19, -16, 65, 0, 0, 71, -4, -4, -4, -4, -4, -4,
        -4, -4, -4, -4, -19, -16, 65, 0, 0,
    );

    let end_in = full_blocks * 24;
    // SAFETY: All emitted bytes are standard Base64 ASCII characters ('A'-'Z', 'a'-'z', '0'-'9',
    // '+', '/'), `in_off + 28 <= end_in + 4 <= len`, and `dst` reserves enough space for all
    // output bytes before writing.
    unsafe {
        let dst = out.as_mut_vec();
        let start_len = dst.len();
        dst.reserve(len.div_ceil(3) * 4);
        let mut out_ptr = dst.as_mut_ptr().add(start_len);
        let src_ptr = bytes.as_ptr();

        let mut in_off = 0usize;
        while in_off < end_in {
            let lo = _mm_loadu_si128(src_ptr.add(in_off).cast());
            let hi = _mm_loadu_si128(src_ptr.add(in_off + 12).cast());
            let v = _mm256_set_m128i(hi, lo);
            let v = _mm256_shuffle_epi8(v, shuf);
            let t0 = _mm256_and_si256(v, mask0);
            let t1 = _mm256_mulhi_epu16(t0, mul0);
            let t2 = _mm256_and_si256(v, mask1);
            let t3 = _mm256_mullo_epi16(t2, mul1);
            let indices = _mm256_or_si256(t1, t3);

            let lut_idx = _mm256_subs_epu8(indices, sub51);
            let is_upper = _mm256_cmpgt_epi8(cmp26, indices);
            let lut_idx = _mm256_or_si256(lut_idx, _mm256_and_si256(is_upper, idx13));
            let offsets = _mm256_shuffle_epi8(lut, lut_idx);
            let ascii = _mm256_add_epi8(indices, offsets);
            _mm256_storeu_si256(out_ptr.cast(), ascii);

            in_off += 24;
            out_ptr = out_ptr.add(32);
        }
        dst.set_len(start_len + full_blocks * 32);
    }
    STANDARD.encode_string(&bytes[end_in..], out);
}

#[inline]
fn encode_base64_into(bytes: &[u8], out: &mut String) {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 28 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                encode_base64_avx2(bytes, out);
            }
            return;
        }
    }
    STANDARD.encode_string(bytes, out);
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
    encode_base64_into(&crate::grid_bytes(values), out);
    out.push('"');
    Ok(())
}

#[inline]
pub(crate) fn write_number(out: &mut String, n: f64) -> Result<()> {
    write_decimal::<false>(out, n)
}

// Most entity coordinates and centroids are exact hundredths. Only bypass formatting
// if converting back to f64 gives exactly the original value.
#[inline]
fn write_decimal<const ROUND: bool>(out: &mut String, n: f64) -> Result<()> {
    ensure!(n.is_finite(), "native numbers must be finite");
    if let Some(scaled) = exact_hundredths(n) {
        if n.is_sign_negative() {
            out.push('-');
        }
        push_u64(out, u64::from(scaled / 100));
        let frac = (scaled % 100) as u8;
        if frac != 0 {
            out.push('.');
            out.push((b'0' + frac / 10) as char);
            let ones = frac % 10;
            if ones != 0 {
                out.push((b'0' + ones) as char);
            }
        }
    } else if ROUND {
        return write_saved_f64_14(out, n);
    } else {
        write!(out, "{n}")?;
    }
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
        out.push_str("tablefunctions[");
        quoted_with_suffix(out, name, "_fn")?;
        out.push_str("] = function()\nreturn ");
        write(out, &mut self.remaining).with_context(|| format!("write native record {name}"))?;
        out.push_str("\nend\nsavedata");
        if self.entities {
            out.push_str("[\"ents\"]");
        }
        out.push('[');
        quoted(out, name)?;
        out.push_str("] = tablefunctions[");
        quoted_with_suffix(out, name, "_fn")?;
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

    #[test]
    fn fast_saved_f64_matches_reference() {
        let mut cases = vec![
            0.0,
            -0.0,
            1.0,
            -1.0,
            std::f64::consts::PI,
            -std::f64::consts::E,
            1e-25,
            -1e-25,
            1e-20,
            -1e-20,
            1e-5,
            0.999999999999999,
            -0.999999999999999,
            1.2345678901234e14,
            1.2345678901234e20,
            -1.2345678901234e20,
            1.2345678901234e25,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            1e-300,
            1e300,
        ];
        for n in [0.07, 4.56, 99.99, 999.99, f64::from(u32::MAX) / 100.0, 1e12] {
            for value in [n, -n] {
                cases.extend([value.next_down(), value, value.next_up()]);
            }
        }
        for exp in -22..=22 {
            let scale = 10_f64.powi(exp);
            for m in [
                1.0,
                1.00000000000001,
                1.234567890123456,
                5.5,
                9.99999999999999,
            ] {
                cases.push(m * scale);
                cases.push(-m * scale);
            }
        }
        for denom in 1..=2000_u32 {
            let v = 1.0 / f64::from(denom);
            cases.push(v);
            cases.push(-v);
            cases.push(f64::from(denom) / 7.0);
            cases.push(f64::from(denom) / 300.0);
        }
        for value in cases {
            let mut got = String::new();
            let saved = write_saved_f64(&mut got, value);
            let rounded: f64 = format!("{value:.13e}").parse().unwrap();
            assert_eq!(saved_f64(value).to_bits(), rounded.to_bits(), "{value:?}");
            let mut expected = String::new();
            let record = WorldValue::Number(rounded).write_numeric(&mut expected);
            assert_eq!(saved.is_ok(), record.is_ok(), "numeric range of {value:?}");
            assert_eq!(
                got,
                expected,
                "saved_f64 mismatch for {value:?} ({:016x})",
                value.to_bits()
            );
        }
    }

    #[test]
    fn fast_base64_matches_standard() {
        for len in 0..=256 {
            let input: Vec<u8> = (0..len).map(|i| ((i * 131 + 17) & 0xff) as u8).collect();
            let mut got = String::from("prefix:");
            encode_base64_into(&input, &mut got);
            let mut expected = String::from("prefix:");
            STANDARD.encode_string(&input, &mut expected);
            assert_eq!(got, expected, "base64 mismatch at len={len}");
        }
        // Full 425 x 425 u16 raster exercising all byte values and SIMD loop tail.
        let big: Vec<u8> = (0_usize..(425 * 425 * 2))
            .map(|i| ((i.wrapping_mul(251) ^ (i >> 7)) & 0xff) as u8)
            .collect();
        let mut got = String::new();
        encode_base64_into(&big, &mut got);
        assert_eq!(got, STANDARD.encode(&big));
    }
}

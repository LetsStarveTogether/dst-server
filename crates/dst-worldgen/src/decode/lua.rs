//! Read the literal subset written by Klei's DataDumper without running Lua.
use std::{borrow::Cow, collections::BTreeMap, io, str};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Number, Value};

use super::WorldValue;

pub(super) const MAX_DEPTH: usize = 128;
pub(super) const MAX_VALUES: usize = 1_000_000;
pub(super) const MAX_SAFE_INTEGER: f64 = ((1_u64 << f64::MANTISSA_DIGITS) - 1) as f64;

#[derive(Copy, Clone)]
pub(super) struct Cursor<'a> {
    rest: &'a [u8],
}

impl<'a> Cursor<'a> {
    pub fn new(rest: &'a [u8]) -> Self {
        Self { rest }
    }

    fn trim(&mut self) {
        self.rest = self.rest.trim_ascii_start();
    }

    pub fn done(&mut self) -> bool {
        self.trim();
        self.rest.is_empty()
    }

    pub fn eat(&mut self, symbol: &[u8]) -> bool {
        self.trim();
        if let Some(rest) = self.rest.strip_prefix(symbol) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    pub fn need(&mut self, symbol: &'static [u8]) -> Result<()> {
        ensure!(self.eat(symbol), "expected {}", str::from_utf8(symbol)?);
        Ok(())
    }

    fn word(&mut self) -> Option<&'a [u8]> {
        self.trim();
        let first = *self.rest.first()?;
        if !first.is_ascii_alphabetic() && first != b'_' {
            return None;
        }
        let len = self
            .rest
            .iter()
            .position(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
            .unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(len);
        self.rest = rest;
        Some(word)
    }

    pub fn keyword(&mut self, expected: &'static [u8]) -> Result<()> {
        ensure!(
            self.word() == Some(expected),
            "expected {}",
            str::from_utf8(expected)?
        );
        Ok(())
    }

    pub fn next_word(&mut self) -> Result<&'a [u8]> {
        self.word().context("expected a native save statement")
    }

    pub fn string_index(&mut self) -> Result<Cow<'a, str>> {
        self.need(b"[")?;
        let key = string(self.value()?)?;
        self.need(b"]")?;
        Ok(key)
    }

    // Return one complete expression as a slice. Only selected slices are interpreted.
    // DataDumper may emit loadstring("...") in otherwise irrelevant Mod data.
    pub fn value(&mut self) -> Result<&'a [u8]> {
        self.trim();
        let start = self.rest;
        let (first, _) = start
            .split_first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing Lua value"))?;
        let len = match first {
            b'{' | b'(' => balanced_len(start)?,
            b'\'' | b'"' => quoted_len(start)?,
            _ => {
                let n = start
                    .iter()
                    .position(|b| {
                        b.is_ascii_whitespace()
                            || matches!(b, b',' | b';' | b'}' | b']' | b')' | b'(')
                    })
                    .unwrap_or(start.len());
                ensure!(n > 0, "missing Lua value");
                if start.get(n) == Some(&b'(') {
                    n + balanced_len(&start[n..])?
                } else {
                    n
                }
            }
        };
        let (value, rest) = start.split_at(len);
        self.rest = rest;
        Ok(value)
    }
}

fn quoted_len(input: &[u8]) -> Result<usize> {
    let quote = input[0];
    let mut pos = 1;
    // Check whole blocks without short-circuiting so long grid strings can be scanned with SIMD.
    for block in input[1..].as_chunks::<32>().0 {
        if block
            .iter()
            .fold(false, |found, &b| found | (b == quote) | (b == b'\\'))
        {
            break;
        }
        pos += block.len();
    }
    while pos < input.len() {
        let byte = input[pos];
        pos += 1;
        if byte == quote {
            return Ok(pos);
        }
        if byte == b'\\' {
            pos += 1;
        }
    }
    Err(io::Error::new(io::ErrorKind::UnexpectedEof, "unterminated Lua string").into())
}

/// Check for references inside values and keys, including escaped spellings of the ID.
pub(super) fn unique_session(source: &[u8], sessions: [&str; 2]) -> Result<bool> {
    let mut seen = false;
    let mut cursor = Cursor::new(source);
    let references_session = |value: &str| sessions.iter().any(|id| value.contains(id));
    while !cursor.done() {
        let found = if matches!(cursor.rest[0], b'"' | b'\'') {
            references_session(&string(cursor.value()?)?)
        } else if let Some(word) = cursor.word() {
            cursor.eat(b"=") && references_session(str::from_utf8(word)?)
        } else {
            cursor.rest = &cursor.rest[1..];
            continue;
        };
        if found {
            if seen {
                return Ok(false);
            }
            seen = true;
        }
    }
    Ok(seen)
}

fn balanced_len(input: &[u8]) -> Result<usize> {
    // The innermost table may still use ["name"] or [index] for a key.
    let mut stack = [0; MAX_DEPTH + 1];
    let mut depth = 0;
    let mut pos = 0;
    while let Some(&byte) = input.get(pos) {
        match byte {
            b'{' | b'[' | b'(' => {
                ensure!(
                    depth < MAX_DEPTH
                        || depth == MAX_DEPTH
                            && byte == b'['
                            && stack[depth - 1] == b'}'
                            && matches!(
                                input[..pos].trim_ascii_end().last(),
                                Some(b'{' | b',' | b';')
                            ),
                    "native table nesting is too deep"
                );
                stack[depth] = match byte {
                    b'{' => b'}',
                    b'[' => b']',
                    _ => b')',
                };
                depth += 1;
            }
            b'}' | b']' | b')' => {
                ensure!(
                    depth > 0 && stack[depth - 1] == byte,
                    "mismatched native delimiters"
                );
                depth -= 1;
                if depth == MAX_DEPTH {
                    ensure!(
                        input[pos + 1..].trim_ascii_start().starts_with(b"="),
                        "expected a native table key"
                    );
                }
                if depth == 0 {
                    return Ok(pos + 1);
                }
            }
            b'"' | b'\'' => {
                pos += quoted_len(&input[pos..])?;
                continue;
            }
            _ => {}
        }
        pos += 1;
    }
    Err(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "unterminated native table or call",
    )
    .into())
}

pub(super) fn string(input: &[u8]) -> Result<Cow<'_, str>> {
    let quote = input.first().context("missing Lua string")?;
    ensure!(
        matches!(quote, b'\'' | b'"') && input.len() >= 2 && input.last() == Some(quote),
        "expected a quoted Lua string"
    );
    let body = &input[1..input.len() - 1];
    if !body.contains(&b'\\') {
        return Ok(Cow::Borrowed(str::from_utf8(body)?));
    }
    let mut bytes = Vec::with_capacity(body.len());
    let mut index = 0;
    while index < body.len() {
        let byte = body[index];
        index += 1;
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let byte = *body.get(index).context("truncated Lua string escape")?;
        index += 1;
        let decoded = match byte {
            b'0'..=b'9' => {
                let mut number = u16::from(byte - b'0');
                for _ in 0..2 {
                    let Some(&digit) = body.get(index).filter(|b| b.is_ascii_digit()) else {
                        break;
                    };
                    number = number * 10 + u16::from(digit - b'0');
                    index += 1;
                }
                u8::try_from(number).context("Lua byte escape exceeds 255")?
            }
            b'a' => 7,
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            b'\r' if body.get(index) == Some(&b'\n') => {
                index += 1;
                b'\n'
            }
            other => other,
        };
        bytes.push(decoded);
    }
    Ok(Cow::Owned(String::from_utf8(bytes)?))
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key<'a> {
    Name(Cow<'a, str>),
    Index(i64),
}

impl<'a> Key<'a> {
    pub fn name(self) -> Result<Cow<'a, str>> {
        match self {
            Self::Name(name) => Ok(name),
            Self::Index(_) => bail!("expected a named Lua key"),
        }
    }

    pub fn index(self) -> Result<i64> {
        match self {
            Self::Index(index) => Ok(index),
            Self::Name(_) => bail!("expected a numeric Lua key"),
        }
    }
}

pub(super) fn table<'a>(
    input: &'a [u8],
    mut visit: impl FnMut(Key<'a>, &'a [u8]) -> Result<()>,
) -> Result<()> {
    let mut cursor = Cursor::new(input);
    cursor.need(b"{")?;
    let mut implicit = 1;
    loop {
        if cursor.eat(b"}") {
            break;
        }
        let mut look = cursor;
        let key = if cursor.eat(b"[") {
            let raw = cursor.value()?;
            cursor.need(b"]")?;
            cursor.need(b"=")?;
            if matches!(raw.first(), Some(b'"' | b'\'')) {
                Key::Name(string(raw)?)
            } else {
                Key::Index(number(raw)?.integer().context("invalid numeric Lua key")?)
            }
        } else if let Some(word) = look.word()
            && look.eat(b"=")
        {
            cursor = look;
            Key::Name(Cow::Borrowed(str::from_utf8(word)?))
        } else {
            let index = implicit;
            implicit += 1;
            Key::Index(index)
        };
        visit(key, cursor.value()?)?;
        if !cursor.eat(b",") && !cursor.eat(b";") {
            cursor.need(b"}")?;
            break;
        }
    }
    ensure!(cursor.done(), "unexpected text after native table");
    Ok(())
}

// Count each visited value once. Unrequested subtrees remain raw slices.
pub(super) fn projected<'a>(
    input: &'a [u8],
    budget: &mut usize,
    mut visit: impl FnMut(Key<'a>, &'a [u8], &mut usize) -> Result<()>,
) -> Result<()> {
    table(input, |key, value| {
        super::world::take_budget(budget, 1)?;
        visit(key, value, budget)
    })
}

pub(super) type Fields<'a> = BTreeMap<Cow<'a, str>, &'a [u8]>;

pub(super) fn named_table<'a>(input: &'a [u8], budget: &mut usize) -> Result<Fields<'a>> {
    let mut entries = BTreeMap::new();
    projected(input, budget, |key, value, _| {
        if let Key::Name(name) = key {
            ensure!(entries.insert(name, value).is_none(), "duplicate Lua key");
        }
        Ok(())
    })?;
    Ok(entries)
}

pub(super) fn fields<'a, const N: usize>(
    input: &'a [u8],
    names: [&str; N],
    budget: &mut usize,
) -> Result<[Option<&'a [u8]>; N]> {
    let mut values = [None; N];
    projected(input, budget, |key, value, _| {
        if let Key::Name(name) = key
            && let Some(i) = names.iter().position(|&n| n == name)
        {
            ensure!(
                values[i].replace(value).is_none(),
                "duplicate Lua key {name}"
            );
        }
        Ok(())
    })?;
    Ok(values)
}

pub(super) fn number(input: &[u8]) -> Result<WorldValue<'static>> {
    let token = str::from_utf8(input)?;
    let n: f64 = token.parse().context("expected a number")?;
    ensure!(n.is_finite(), "expected a finite number");
    let value = WorldValue::Number(n);
    if n.fract() == 0.0 && token.contains(['.', 'e', 'E']) {
        ensure!(
            decimal_matches_integer(token, value.integer()?),
            "native number lost precision rounding to an integer"
        );
    } else if n.abs() > MAX_SAFE_INTEGER {
        let integer = token.parse::<i128>()?;
        ensure!(
            (i128::from(i64::MIN)..=i128::from(u64::MAX)).contains(&integer),
            "native integer out of range"
        );
        if integer != n as i128 {
            return Ok(WorldValue::ExactNumber(Number::from(integer)));
        }
    }
    Ok(value)
}

// Compare decimal positions and significant digits without expanding the exponent.
fn decimal_matches_integer(token: &str, integer: i128) -> bool {
    let (mantissa, exponent) = token.split_once(['e', 'E']).unwrap_or((token, "0"));
    let places = mantissa.split_once('.').map_or(0, |(_, tail)| tail.len());
    let digits = mantissa.trim_start_matches(['+', '-', '0', '.']);
    if integer == 0 {
        return digits.is_empty();
    }
    let expected = integer.abs().to_string();
    let width = digits.bytes().filter(u8::is_ascii_digit).count();
    exponent.parse() == Ok(expected.len() as i64 + places as i64 - width as i64)
        && digits
            .trim_end_matches(['0', '.'])
            .bytes()
            .filter(u8::is_ascii_digit)
            .eq(expected.trim_end_matches('0').bytes())
}

pub(super) fn json_table(input: &[u8], budget: &mut usize) -> Result<Value> {
    ensure!(input.first() == Some(&b'{'), "expected a Lua table");
    json_value(input, budget)
}

#[cfg(test)]
pub(super) fn json(input: &[u8]) -> Result<Value> {
    json_value(input, &mut MAX_VALUES.clone())
}

pub(super) fn json_value(input: &[u8], budget: &mut usize) -> Result<Value> {
    if !input.starts_with(b"{") {
        return WorldValue::read(input, budget)?.json();
    }
    let mut names = Map::new();
    let mut indices = BTreeMap::new();
    projected(input, budget, |key, raw, budget| {
        let value = json_value(raw, budget)?;
        let previous = match key {
            Key::Name(name) => names.insert(name.into_owned(), value),
            Key::Index(index) => indices.insert(index, value),
        };
        ensure!(previous.is_none(), "duplicate Lua key");
        Ok(())
    })?;
    if names.is_empty()
        && !indices.is_empty()
        && indices.keys().copied().zip(1..).all(|(a, b)| a == b)
    {
        Ok(Value::Array(indices.into_values().collect()))
    } else {
        for (index, value) in indices {
            ensure!(
                names.insert(index.to_string(), value).is_none(),
                "ambiguous numeric and string keys"
            );
        }
        Ok(Value::Object(names))
    }
}

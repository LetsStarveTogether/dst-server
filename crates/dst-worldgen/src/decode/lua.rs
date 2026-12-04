//! Read the literal subset written by Klei's DataDumper without running Lua.
use std::{borrow::Cow, collections::BTreeMap, io, str};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

pub(super) const MAX_DEPTH: usize = 128;
pub(super) const MAX_VALUES: usize = 1_000_000;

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
pub(super) fn unique_string_containing(mut source: &[u8], needle: &str) -> Result<bool> {
    let mut seen = false;
    while let Some(start) = source.iter().position(|b| matches!(b, b'"' | b'\'')) {
        let quoted = &source[start..];
        let len = quoted_len(quoted)?;
        if string(&quoted[..len])?.contains(needle) {
            if seen {
                return Ok(false);
            }
            seen = true;
        }
        source = &quoted[len..];
    }
    Ok(seen)
}

fn balanced_len(input: &[u8]) -> Result<usize> {
    let mut stack = [0; MAX_DEPTH];
    let mut depth = 0;
    let mut pos = 0;
    while let Some(&byte) = input.get(pos) {
        match byte {
            b'{' | b'[' | b'(' => {
                ensure!(depth < stack.len(), "native table nesting is too deep");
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
                Key::Index(
                    str::from_utf8(raw)?
                        .parse()
                        .context("invalid numeric Lua key")?,
                )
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

pub(super) fn named<'a>(
    input: &'a [u8],
    mut visit: impl FnMut(&str, &'a [u8]) -> Result<()>,
) -> Result<()> {
    table(input, |key, value| {
        if let Key::Name(name) = key {
            visit(&name, value)?;
        }
        Ok(())
    })
}

pub(super) fn number(input: &[u8]) -> Result<f64> {
    let n: f64 = str::from_utf8(input)?
        .parse()
        .context("expected a number")?;
    ensure!(n.is_finite(), "expected a finite number");
    Ok(n)
}

pub(super) fn json_table(input: &[u8]) -> Result<Value> {
    ensure!(input.first() == Some(&b'{'), "expected a Lua table");
    json(input)
}

pub(super) fn json(input: &[u8]) -> Result<Value> {
    // Expansion into serde_json values costs substantially more memory than source bytes.
    let mut budget = MAX_VALUES;
    json_value(input, &mut budget)
}

fn json_value(input: &[u8], budget: &mut usize) -> Result<Value> {
    *budget = budget
        .checked_sub(1)
        .context("native table exceeds the projected value limit")?;
    match input {
        b"nil" => Ok(Value::Null),
        b"true" => Ok(Value::Bool(true)),
        b"false" => Ok(Value::Bool(false)),
        [b'"' | b'\'', ..] => Ok(Value::String(string(input)?.into_owned())),
        [b'{', ..] => {
            let mut names = Map::new();
            let mut indices = BTreeMap::new();
            table(input, |key, raw| {
                let value = json_value(raw, budget)?;
                match key {
                    Key::Name(name) => {
                        names.insert(name.into_owned(), value);
                    }
                    Key::Index(index) => {
                        indices.insert(index, value);
                    }
                }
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
        _ => {
            let token = str::from_utf8(input)?;
            if let Ok(n) = token.parse::<i64>() {
                return Ok(n.into());
            }
            if let Ok(n) = token.parse::<u64>() {
                return Ok(n.into());
            }
            Ok(Value::from(number(input)?))
        }
    }
}

//! Read the static Lua 5.1 data subset used by DST configuration and metadata.

use anyhow::Result;
use serde_json::Value;

pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;

pub const MAX_NESTING: usize = 64;

pub const MAX_TOKENS: usize = 65_536;

pub const MAX_SAFE_INTEGER: i64 = (1_i64 << 53) - 1;

/// Parse one literal; Lua's empty table is represented as a JSON object.
pub fn parse_literal(source: &str) -> Result<Value> {
    todo!()
}

/// Read a returned object, an empty configuration, or KLEI 1 metadata.
/// A single terminal NUL is accepted for native snapshot metadata.
pub fn parse_return_table(source: &str) -> Result<Value> {
    todo!()
}

/// Render a finite JSON value as literal Lua data; null has no supported mapping.
pub fn render_literal(value: &Value) -> Result<String> {
    todo!()
}

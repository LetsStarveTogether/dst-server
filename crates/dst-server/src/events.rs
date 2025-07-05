//! Native game event validation using the frozen producer contract.

use crate::{model, process::MAX_PROTOCOL_LINE_BYTES};
use serde_json::Value;

pub const MAX_EVENT_BYTES: usize = MAX_PROTOCOL_LINE_BYTES - b"DST_OTEL|\n".len();

/// Self-contained schema for all supported version 3 game events.
pub fn schema() -> &'static Value {
    todo!()
}

/// Validate a complete native event without changing its values.
pub fn validate(value: &Value) -> model::Result<()> {
    todo!()
}

/// Parse and validate a native JSON record, retaining nulls and exact numbers.
pub fn parse(source: &str) -> model::Result<Value> {
    todo!()
}

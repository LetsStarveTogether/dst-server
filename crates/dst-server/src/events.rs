//! Typed game events received from the Lua producer.

pub mod coverage;
pub mod types;

pub use crate::client::{StreamKind, Subscription, SubscriptionBatch};
pub use crate::validation::FiniteNumber;
pub use types::{EVENT_NAMES, GameEvent};

use serde::{Deserialize, Serialize};
use serde_json::{Value, error::Category, json};

use crate::{model, process::MAX_PROTOCOL_LINE_BYTES, validation};

pub const MAX_EVENT_BYTES: usize = MAX_PROTOCOL_LINE_BYTES - b"DST_OTEL|\n".len();

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectionReason {
    Length,
    JsonEof,
    JsonSyntax,
    JsonData,
    JsonIo,
    Complexity,
    Schema,
    Nonce,
    Generation,
    Sequence,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JsonPosition {
    pub line: usize,
    pub column: usize,
}

#[derive(Serialize)]
pub(crate) struct Rejection {
    pub reason: RejectionReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<JsonPosition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(skip)]
    message: &'static str,
}

fn rejected(message: &'static str, reason: RejectionReason) -> Rejection {
    Rejection {
        reason,
        position: None,
        field: None,
        message,
    }
}

impl From<Rejection> for model::Error {
    fn from(error: Rejection) -> Self {
        Self::new(model::ErrorCode::Invalid, error.message).with_details(json!(error))
    }
}

impl GameEvent {
    pub fn into_value(self) -> Value {
        serde_json::to_value(self).expect("serializable game event")
    }
}

/// Decode a complete native event without changing its values.
pub fn validate(value: &Value) -> model::Result<GameEvent> {
    check_complexity(value)?;
    let source = encode(value)?;
    decode(value, &source).map_err(Into::into)
}

fn encode(event: &impl Serialize) -> model::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(event).map_err(|_| {
        model::Error::invalid("event", "game event must contain finite JSON values")
    })?;
    check_length(bytes.len())?;
    Ok(bytes)
}

fn check_length(bytes: usize) -> Result<(), Rejection> {
    if bytes > MAX_EVENT_BYTES {
        return Err(rejected(
            "game event exceeds byte limit",
            RejectionReason::Length,
        ));
    }
    Ok(())
}

fn check_complexity(value: &Value) -> Result<(), Rejection> {
    let mut stack = vec![(value, 0)];
    let mut nodes = 0;
    while let Some((value, depth)) = stack.pop() {
        nodes += 1;
        if depth > 64 || nodes > 65_536 {
            return Err(rejected(
                "game event exceeds complexity limit",
                RejectionReason::Complexity,
            ));
        }
        match value {
            Value::Object(fields) => stack.extend(fields.values().map(|value| (value, depth + 1))),
            Value::Array(items) => stack.extend(items.iter().map(|value| (value, depth + 1))),
            _ => {}
        }
    }
    Ok(())
}

fn decode(value: &Value, source: &[u8]) -> Result<GameEvent, Rejection> {
    // Deserializing from &Value can change numbers in flattened event payloads.
    let mut deserializer = serde_json::Deserializer::from_slice(source);
    let event = validation::decode(&mut deserializer).map_err(|error| Rejection {
        field: Some(error.path),
        ..rejected("invalid game event", RejectionReason::Schema)
    })?;
    // Serde also accepts positional arrays for named structs, even in nested fields.
    if serde_json::to_value(&event).expect("serializable game event") != *value {
        return Err(rejected(
            "invalid game event shape",
            RejectionReason::Schema,
        ));
    }
    Ok(event)
}

/// Parse a native record, retaining explicit nulls and exact JSON numbers.
pub fn parse(source: impl AsRef<[u8]>) -> model::Result<GameEvent> {
    parse_frame(source.as_ref()).map_err(Into::into)
}

pub(crate) fn parse_frame(source: &[u8]) -> Result<GameEvent, Rejection> {
    check_length(source.len())?;
    let value = model::parse_unique_json(source).map_err(|error| {
        let reason = match error.classify() {
            Category::Eof => RejectionReason::JsonEof,
            Category::Syntax => RejectionReason::JsonSyntax,
            Category::Data => RejectionReason::JsonData,
            Category::Io => RejectionReason::JsonIo,
        };
        Rejection {
            position: Some(JsonPosition {
                line: error.line(),
                column: error.column(),
            }),
            ..rejected("game event must be valid JSON", reason)
        }
    })?;
    check_complexity(&value)?;
    decode(&value, source)
}

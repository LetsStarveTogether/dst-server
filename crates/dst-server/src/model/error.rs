use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize, Serializer, ser::SerializeStruct};
use serde_json::{Value, json};

use super::{ErrorCode, Outcome, ShardStopped, StopResult};
use crate::{
    driver::DriverError,
    recovery::RecoveryErrorReason,
    worldgen::{GenerationRejection, NativeAttempts},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
#[serde(deny_unknown_fields)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, rename = "details")]
    pub context: ErrorContext,
    #[serde(skip)]
    requires_repair: bool,
    #[serde(skip)]
    cleanup_failed: bool,
}

/// Preserve typed SDK errors and their operation context at adapter boundaries.
impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        if let Some(shared) = error.downcast_ref::<std::sync::Arc<anyhow::Error>>() {
            return Self::from_ref(shared);
        }
        Self::from_ref(&error)
    }
}

impl From<dst_assets::Error> for Error {
    fn from(error: dst_assets::Error) -> Self {
        Self::from_asset_error(&error, error.to_string())
    }
}

impl Error {
    fn from_asset_error(error: &dst_assets::Error, message: String) -> Self {
        match error {
            dst_assets::Error::NotFound(_) => Self::new(ErrorCode::NotFound, message),
            dst_assets::Error::InvalidPath(_) | dst_assets::Error::InvalidFormat(_) => {
                Self::new(ErrorCode::Invalid, message)
            }
            dst_assets::Error::Unsupported(_) => Self::new(ErrorCode::Unsupported, message),
            dst_assets::Error::LimitExceeded {
                resource,
                limit,
                actual,
            } => Self::new(ErrorCode::Overflow, message).with_details(json!({
                "resource": resource,
                "limit": limit,
                "actual": actual,
            })),
            dst_assets::Error::Conflict(_) => Self::new(ErrorCode::Conflict, message),
            dst_assets::Error::Io(io) => Self::from_io(io, message),
        }
    }

    fn from_io(io: &std::io::Error, message: String) -> Self {
        use std::io::ErrorKind;
        let code = match io.kind() {
            ErrorKind::NotFound => ErrorCode::NotFound,
            ErrorKind::AlreadyExists => ErrorCode::Conflict,
            ErrorKind::WouldBlock => ErrorCode::Busy,
            ErrorKind::TimedOut => ErrorCode::Timeout,
            ErrorKind::Unsupported => ErrorCode::Unsupported,
            ErrorKind::StorageFull | ErrorKind::FileTooLarge => ErrorCode::Internal,
            _ => ErrorCode::Invalid,
        };
        let failure = Self::new(code, message);
        match io.raw_os_error() {
            Some(errno) => failure.with_details(json!({"errno": errno})),
            None => failure,
        }
    }

    fn from_ref(error: &anyhow::Error) -> Self {
        if let Some(error) = error.downcast_ref::<Self>() {
            return error.clone();
        }
        if let Some(asset_err) = error.downcast_ref::<dst_assets::Error>() {
            return Self::from_asset_error(asset_err, format!("{error:#}"));
        }
        if let Some(error) = error.downcast_ref::<crate::logs::JournalCursorError>() {
            return Self::new(ErrorCode::StaleReference, error.to_string())
                .with_details(json!({"cursor": error.cursor}));
        }
        if let Some(error) = error.downcast_ref::<crate::logs::LogProcessError>() {
            return Self::new(ErrorCode::Internal, error.to_string()).with_details(json!({
                "returncode": error.returncode,
                "diagnostics": error.diagnostics,
                "diagnostics_truncated": error.diagnostics_truncated,
            }));
        }
        let message = format!("{error:#}");
        if error.is::<tokio::time::error::Elapsed>() {
            return Self::new(ErrorCode::Timeout, message);
        }
        let Some(io) = error.downcast_ref::<std::io::Error>() else {
            return Self::new(ErrorCode::Invalid, message);
        };
        Self::from_io(io, message)
    }

    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            context: ErrorContext::Empty,
            requires_repair: false,
            cleanup_failed: false,
        }
    }

    pub fn with_context(mut self, context: ErrorContext) -> Self {
        self.context = context;
        self
    }

    /// Arbitrary diagnostics do not confer control or submission state.
    pub fn with_details(self, details: Value) -> Self {
        self.with_context(details.into())
    }

    /// A stock generator rejected all attempts. Arbitrary callback diagnostics do not qualify.
    pub fn is_generation_exhausted(&self) -> bool {
        let ErrorContext::Local(diagnostic) = &self.context else {
            return false;
        };
        self.code == ErrorCode::Unknown
            && matches!(
                diagnostic.as_ref(),
                LocalDiagnostic::Attempts { exhaustion_by_shard, .. } if !exhaustion_by_shard.is_empty()
            )
    }

    pub fn details(&self) -> Value {
        serde_json::to_value(&self.context).expect("serializable error context")
    }

    pub(crate) fn with_public(self, details: PublicError) -> Self {
        self.with_context(ErrorContext::Public(Box::new(details)))
    }

    /// Only trusted control replies establish submission. Lua diagnostics are opaque.
    pub fn submitted(&self) -> Option<bool> {
        let facts = self.public()?;
        if facts.applied == Some(true) || facts.operation_succeeded == Some(true) {
            Some(true)
        } else {
            facts.submitted
        }
    }

    pub fn public(&self) -> Option<&PublicError> {
        match &self.context {
            ErrorContext::Public(details) => Some(details),
            _ => None,
        }
    }

    pub fn invalid(field: &str, message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Invalid, message).with_public(PublicError {
            field: Some(field.into()),
            ..Default::default()
        })
    }

    pub(crate) fn command(&self) -> Option<&str> {
        match &self.context {
            ErrorContext::Check { command, .. } | ErrorContext::Unconfirmed { command, .. } => {
                Some(command)
            }
            ErrorContext::Health(_) => Some("health"),
            _ => None,
        }
    }

    pub(crate) fn failed_shards(&self) -> BTreeSet<String> {
        match &self.context {
            ErrorContext::Check { shards, .. } => shards.clone(),
            ErrorContext::Health(failures) => failures.keys().cloned().collect(),
            _ => BTreeSet::new(),
        }
    }

    pub(crate) fn driver(&self) -> Option<&DriverError> {
        match &self.context {
            ErrorContext::Driver(error) => Some(error),
            _ => None,
        }
    }

    pub(crate) fn recovery(self, shard: impl Into<String>, reason: RecoveryErrorReason) -> Self {
        self.with_context(ErrorContext::Local(Box::new(LocalDiagnostic::Recovery {
            shard: shard.into(),
            reason,
        })))
    }

    pub(crate) fn configuration(field: &str, message: impl Into<String>) -> Self {
        Self::invalid(field, message).requiring_repair()
    }

    pub(crate) fn requiring_repair(mut self) -> Self {
        self.requires_repair = true;
        self
    }

    pub(crate) fn requires_repair(&self) -> bool {
        self.requires_repair
    }

    pub(crate) fn with_cleanup_failure(mut self) -> Self {
        self.cleanup_failed = true;
        self
    }

    pub(crate) fn cleanup_failed(&self) -> bool {
        self.cleanup_failed
    }

    pub(crate) fn internal(message: impl fmt::Display) -> Self {
        Self::new(ErrorCode::Internal, message.to_string())
    }

    pub(crate) fn shutdown(code: ErrorCode) -> Self {
        Self::new(code, "room shutdown is in progress").with_context(ErrorContext::Shutdown)
    }

    pub(crate) fn is_shutdown(&self) -> bool {
        matches!(self.code, ErrorCode::Unknown | ErrorCode::NotReady)
            && matches!(self.context, ErrorContext::Shutdown)
    }
}

/// Only these fields may accompany an error across the Host interface.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PublicError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submitted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_succeeded: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(untagged, from = "Value")]
pub enum ErrorContext {
    #[default]
    Empty,
    Diagnostic(Value),
    Public(Box<PublicError>),
    #[serde(serialize_with = "shutdown")]
    Shutdown,
    Driver(Box<DriverError>),
    Check {
        command: String,
        shards: BTreeSet<String>,
        cause: Box<ErrorContext>,
    },
    #[serde(serialize_with = "health")]
    Health(BTreeMap<String, Error>),
    Unconfirmed {
        command: String,
        shard: String,
        cause: Box<Error>,
        #[serde(skip_serializing_if = "Option::is_none")]
        dispatch: Option<Box<Error>>,
    },
    Stopped(Box<StopResult>),
    StopShard {
        stopped: Option<Box<ShardStopped>>,
        force_requested: bool,
        cause: Box<ErrorContext>,
    },
    Cleanup {
        #[serde(flatten, serialize_with = "cause_fields")]
        cause: Box<ErrorContext>,
        cleanup: Box<Outcome<StopResult>>,
    },
    Local(Box<LocalDiagnostic>),
}

// A JSON object from a Lua error is never an Agent control receipt.
impl From<Value> for ErrorContext {
    fn from(value: Value) -> Self {
        if value.is_null() {
            Self::Empty
        } else {
            Self::Diagnostic(value)
        }
    }
}

impl ErrorContext {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub(crate) fn diagnostic(&self) -> Option<Value> {
        match self {
            Self::Local(value) => Some(json!(value)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum LocalDiagnostic {
    Recovery {
        shard: String,
        reason: RecoveryErrorReason,
    },
    Reap {
        #[serde(flatten, serialize_with = "cause_fields")]
        cause: ErrorContext,
        reap: Error,
    },
    Attempts {
        #[serde(flatten, serialize_with = "cause_fields")]
        cause: ErrorContext,
        attempts_by_shard: BTreeMap<String, Option<NativeAttempts>>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        exhaustion_by_shard: BTreeMap<String, GenerationRejection>,
    },
    PreloadCleanup {
        #[serde(flatten, serialize_with = "cause_fields")]
        cause: ErrorContext,
        cleanup_failed: bool,
    },
}

fn shutdown<S: Serializer>(serializer: S) -> Result<S::Ok, S::Error> {
    let mut details = serializer.serialize_struct("Shutdown", 1)?;
    details.serialize_field("reason", "shutdown")?;
    details.end()
}

fn health<S: Serializer>(
    failures: &BTreeMap<String, Error>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut details = serializer.serialize_struct("Health", 3)?;
    details.serialize_field("command", "health")?;
    details.serialize_field("shards", &failures.keys().collect::<Vec<_>>())?;
    details.serialize_field("failures", failures)?;
    details.end()
}

// Keep the recursive cause out of Serde's nested FlatMapSerializer types.
fn cause_fields<S: Serializer>(cause: &ErrorContext, serializer: S) -> Result<S::Ok, S::Error> {
    match serde_json::to_value(cause).map_err(serde::ser::Error::custom)? {
        Value::Null => serializer.serialize_struct("Cause", 0)?.end(),
        Value::Object(fields) => fields.serialize(serializer),
        value => {
            let mut details = serializer.serialize_struct("Cause", 1)?;
            details.serialize_field("cause", &value)?;
            details.end()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_diagnostics_do_not_authorize_control_transitions() {
        let raw = json!({"code":"unknown", "message":"Mod error", "details":{
            "reason":"shutdown", "command":"health", "shards":["Caves"], "submitted":true
        }});
        let error: Error = serde_json::from_value(raw.clone()).unwrap();
        assert!(!error.is_shutdown());
        assert!(error.command().is_none());
        assert!(error.failed_shards().is_empty());
        assert!(error.submitted().is_none());
        assert_eq!(json!(error), raw);
        let shutdown = Error::shutdown(ErrorCode::Unknown);
        assert!(shutdown.is_shutdown());
        assert_eq!(shutdown.details(), json!({"reason":"shutdown"}));
    }
}

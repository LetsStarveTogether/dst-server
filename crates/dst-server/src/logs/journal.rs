//! Select journal files and units, decode native fields and page by cursor.

use super::{Diagnostics, LogOutput, LogProcessError, OUTPUT_BYTES, RECORD_BYTES};
use crate::Error;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    borrow::Cow,
    ffi::OsString,
    future::{Future, pending},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::timeout;

#[derive(Debug, thiserror::Error)]
#[error("journal cursor is unavailable for the selected query")]
pub struct JournalCursorError {
    pub cursor: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Forward,
    #[default]
    Backward,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JournalQuery {
    pub limit: Option<usize>,
    pub direction: Option<Direction>,
    pub cursor: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub namespace: Option<String>,
    pub grep: Option<String>,
}
impl JournalQuery {
    pub fn follow() -> Self {
        Self {
            direction: Some(Direction::Forward),
            ..Self::default()
        }
    }
    pub fn from_value(value: Value) -> crate::Result<Self> {
        if !value.is_object() {
            return Err(Error::invalid(
                "query",
                "journal query must be a JSON object",
            ));
        }
        serde_json::from_value(value).map_err(|e| Error::invalid("query", e.to_string()))
    }
    fn page_size(&self) -> usize {
        self.limit.unwrap_or(100)
    }
    fn page_lines(&self) -> Result<usize> {
        self.page_size()
            .checked_add(1 + usize::from(self.cursor.is_some()))
            .context("journal limit is too large")
    }
    fn arguments(&self) -> [(&'static str, &Option<String>); 5] {
        [
            ("cursor", &self.cursor),
            ("since", &self.since),
            ("until", &self.until),
            ("namespace", &self.namespace),
            ("grep", &self.grep),
        ]
    }
    pub fn validate(&self) -> crate::Result<()> {
        for (field, value) in self.arguments() {
            if value
                .as_ref()
                .is_some_and(|v| v.trim().is_empty() || v.contains(['\0', '\r', '\n']))
            {
                return Err(Error::invalid(
                    field,
                    "journal query values cannot be empty or contain NUL or newline",
                ));
            }
        }
        if self.cursor.is_some() && self.since.is_some() {
            return Err(Error::invalid(
                "cursor",
                "journal cursor and since cannot be combined",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "JournalFields")]
pub struct JournalRecord {
    pub fields: Map<String, Value>,
}
#[derive(Deserialize)]
struct JournalFields {
    fields: Map<String, Value>,
}
impl TryFrom<JournalFields> for JournalRecord {
    type Error = Error;
    fn try_from(value: JournalFields) -> crate::Result<Self> {
        Self::from_fields(value.fields)
    }
}
impl JournalRecord {
    pub fn from_fields(fields: Map<String, Value>) -> crate::Result<Self> {
        let invalid = |reason| {
            Error::invalid(
                "fields",
                format!("invalid journalctl JSON record: {reason}"),
            )
        };
        if !fields.values().all(valid_field) {
            return Err(invalid("invalid journal field value"));
        }
        let metadata = || invalid("invalid journal record metadata");
        fields
            .get("__CURSOR")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.contains(['\0', '\r', '\n']))
            .ok_or_else(metadata)?;
        let timestamp = fields
            .get("__REALTIME_TIMESTAMP")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(metadata)?;
        if !timestamp
            .parse::<u64>()
            .is_ok_and(|t| t <= 253_402_300_799_999_999)
        {
            return Err(invalid(
                "journal timestamp is outside the supported datetime range",
            ));
        }
        Ok(Self { fields })
    }
    pub fn cursor(&self) -> &str {
        self.fields
            .get("__CURSOR")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
    pub fn timestamp_us(&self) -> u64 {
        self.fields
            .get("__REALTIME_TIMESTAMP")
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok())
            .unwrap_or_default()
    }
    pub fn emitting_unit(&self, user: bool) -> Option<&str> {
        self.fields
            .get(if user {
                "_SYSTEMD_USER_UNIT"
            } else {
                "_SYSTEMD_UNIT"
            })?
            .as_str()
            .filter(|s| !s.is_empty())
    }

    pub fn unit(&self) -> String {
        ["UNIT", "_SYSTEMD_USER_UNIT", "_SYSTEMD_UNIT"]
            .iter()
            .filter_map(|key| self.fields.get(*key))
            .find(|value| match value {
                Value::Null => false,
                Value::String(text) => !text.is_empty(),
                Value::Array(items) => !items.is_empty(),
                _ => true,
            })
            .map(|value| field_text(value).unwrap_or_default())
            .unwrap_or_default()
    }
    pub fn message(&self) -> String {
        self.fields
            .get("MESSAGE")
            .map(|value| field_text(value).unwrap_or_default())
            .unwrap_or_default()
    }

    /// Decode a single MESSAGE field without altering bytes or joining repeated fields.
    pub fn message_utf8(value: &Value) -> Option<Cow<'_, str>> {
        match value {
            Value::String(text) => Some(Cow::Borrowed(text)),
            Value::Array(items) => String::from_utf8(field_bytes(items)?).ok().map(Cow::Owned),
            _ => None,
        }
    }
}

fn field_bytes(items: &[Value]) -> Option<Vec<u8>> {
    items
        .iter()
        .map(|v| u8::try_from(v.as_u64()?).ok())
        .collect()
}

fn valid_field(value: &Value) -> bool {
    match value {
        Value::Null | Value::String(_) => true,
        Value::Array(items) => {
            items.iter().all(|v| v.as_u64().is_some_and(|n| n <= 255))
                || items.iter().all(valid_field)
        }
        _ => false,
    }
}

fn field_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some(String::new()),
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            if let Some(bytes) = field_bytes(items) {
                return Some(String::from_utf8_lossy(&bytes).into_owned());
            }
            Some(
                items
                    .iter()
                    .map(field_text)
                    .collect::<Option<Vec<_>>>()?
                    .join("\n"),
            )
        }
        _ => None,
    }
}

fn valid_unit(unit: &str) -> bool {
    if unit.is_empty() || unit.len() > 255 || unit.starts_with(['-', '.']) {
        return false;
    }
    let mut bytes = unit.bytes();
    while let Some(byte) = bytes.next() {
        if byte.is_ascii_alphanumeric() || b":_.@*?[]-".contains(&byte) {
            continue;
        }
        if byte != b'\\' || bytes.next() != Some(b'x') {
            return false;
        }
        let (Some(first), Some(second)) = (bytes.next(), bytes.next()) else {
            return false;
        };
        if !b"0123456789abcdef".contains(&first)
            || !b"0123456789abcdef".contains(&second)
            || (first == b'0' && second == b'0')
        {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct JournalResult {
    pub records: Vec<JournalRecord>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub diagnostics: String,
    pub diagnostics_truncated: bool,
}

#[derive(Clone, Copy)]
pub enum JournalUnits<'a> {
    System(&'a [String]),
    User(&'a [String]),
    All { user: bool },
}

impl<'a> JournalUnits<'a> {
    pub fn for_manager(user: bool, units: Option<&'a [String]>) -> Self {
        match units {
            Some(units) if user => Self::User(units),
            Some(units) => Self::System(units),
            None => Self::All { user },
        }
    }

    fn append_to(self, command: &mut Vec<OsString>) -> Result<()> {
        let (flag, patterns) = match self {
            Self::All { user } => {
                command.push(if user { "--user" } else { "--system" }.into());
                return Ok(());
            }
            // With SplitMode=uid, a system unit's stdout can be in a user's journal.
            Self::System(units) => ("--unit", units),
            Self::User(units) => ("--user-unit", units),
        };
        ensure!(
            !patterns.is_empty(),
            "journal logs require at least one explicit unit pattern"
        );
        let mut seen = std::collections::HashSet::new();
        for unit in patterns {
            ensure!(valid_unit(unit), "invalid journal unit pattern");
            if seen.insert(unit) {
                command.push(format!("{flag}={unit}").into());
            }
        }
        Ok(())
    }
}

pub struct JournalLogs {
    pub timeout: Duration,
    pub executable: PathBuf,
    pub max_record_bytes: usize,
    pub max_output_bytes: usize,
}
impl Default for JournalLogs {
    fn default() -> Self {
        Self {
            executable: "journalctl".into(),
            timeout: super::DEFAULT_TIMEOUT,
            max_record_bytes: RECORD_BYTES,
            max_output_bytes: OUTPUT_BYTES,
        }
    }
}
impl JournalLogs {
    pub fn command(
        &self,
        units: Option<JournalUnits<'_>>,
        request: &JournalQuery,
        follow: bool,
    ) -> crate::Result<Vec<OsString>> {
        request.validate()?;
        if follow && request.direction == Some(Direction::Backward) {
            return Err(Error::invalid(
                "direction",
                "journal follow requires forward direction",
            ));
        }
        let mut command = vec![
            self.executable.clone().into_os_string(),
            "--no-pager".into(),
            "--all".into(),
            "--output=json".into(),
        ];
        if let Some(scope) = units {
            scope.append_to(&mut command)?;
        }
        if follow {
            if request.cursor.is_some() && request.limit.is_some() {
                return Err(Error::invalid(
                    "cursor",
                    "journal follow cannot combine a cursor with a line limit",
                ));
            }
            command.push("--follow".into());
            let anchored = request.since.is_some() || request.cursor.is_some();
            if anchored {
                command.push("--boot=all".into());
            }
            if let Some(limit) = request.limit {
                command.push(format!("--lines={limit}").into());
            } else if anchored {
                command.push("--no-tail".into());
            } else {
                command.push("--lines=0".into());
            }
        } else {
            if request.page_size() == 0 {
                return Err(Error::invalid(
                    "limit",
                    "journal query limit must be positive",
                ));
            }
            let count = request.page_lines()?;
            if request.direction.unwrap_or_default() == Direction::Backward {
                command.push(format!("--lines={count}").into());
                command.push("--reverse".into());
            }
        }
        for (name, value) in request.arguments() {
            if let Some(value) = value {
                command.push(format!("--{name}={value}").into());
            }
        }
        Ok(command)
    }

    pub async fn query(
        &self,
        units: Option<JournalUnits<'_>>,
        request: &JournalQuery,
    ) -> crate::Result<JournalResult> {
        self.query_with(units, request, self.timeout).await
    }

    pub async fn query_with(
        &self,
        units: Option<JournalUnits<'_>>,
        request: &JournalQuery,
        timeout: Duration,
    ) -> crate::Result<JournalResult> {
        Ok(self
            .query_cancellable(units, request, timeout, pending())
            .await?)
    }

    /// Await cancellation and child cleanup before returning an interrupted error.
    pub async fn query_cancellable(
        &self,
        units: Option<JournalUnits<'_>>,
        request: &JournalQuery,
        completion_timeout: Duration,
        cancelled: impl Future<Output = ()>,
    ) -> Result<JournalResult> {
        self.query_fields(units, request, None, completion_timeout, cancelled)
            .await
    }

    pub(crate) async fn query_fields(
        &self,
        units: Option<JournalUnits<'_>>,
        request: &JournalQuery,
        fields: Option<&str>,
        completion_timeout: Duration,
        cancelled: impl Future<Output = ()>,
    ) -> Result<JournalResult> {
        ensure!(
            !completion_timeout.is_zero(),
            "log completion timeout must be positive"
        );
        let mut command = self.command(units, request, false)?;
        if let Some(fields) = fields {
            command.push(format!("--output-fields={fields}").into());
        }
        let limit = request.page_size();
        // Older journalctl interprets --lines=+N as a request for the newest N entries.
        let forward = request.direction == Some(Direction::Forward);
        let max_lines = if forward {
            Some(request.page_lines()?)
        } else {
            None
        };
        let output = LogOutput::spawn(
            command,
            self.max_record_bytes,
            Some(self.max_output_bytes),
            max_lines,
            None,
        )?;
        let mut stream = JournalStream {
            output,
            cursor: request.cursor.clone(),
            allow_no_match: request.grep.is_some(),
        };
        let result = tokio::select! {
            biased;
            _ = cancelled => Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted, "journal query cancelled",
            ).into()),
            result = timeout(completion_timeout, async {
                let mut records = Vec::new();
                let mut has_more = false;
                while let Some(record) = stream.next_raw().await? {
                    if request.cursor.as_deref() == Some(record.cursor()) {
                        bail!(JournalCursorError { cursor: record.cursor().to_owned() });
                    }
                    if records.len() < limit {
                        records.push(record);
                    } else {
                        has_more = true;
                        if forward {
                            break;
                        }
                    }
                }
                Ok((records, has_more))
            }) => result.context("journal query timed out").flatten(),
        };
        let (records, has_more) = super::finish_read(result, stream.close_raw().await)?;
        Ok(JournalResult {
            next_cursor: records.last().map(|record| record.cursor().to_owned()),
            records,
            has_more,
            diagnostics: stream.diagnostics(),
            diagnostics_truncated: stream.diagnostics_truncated(),
        })
    }

    pub async fn follow(
        &self,
        units: Option<JournalUnits<'_>>,
        request: &JournalQuery,
    ) -> crate::Result<JournalStream> {
        if self.max_output_bytes == 0 {
            return Err(Error::invalid(
                "max_output_bytes",
                "log output byte limits must be positive integers",
            ));
        }
        let command = self.command(units, request, true)?;
        Ok(JournalStream {
            output: LogOutput::spawn(command, self.max_record_bytes, None, None, None)?,
            cursor: request.cursor.clone(),
            allow_no_match: false,
        })
    }
}

/// Dropping the stream requests cleanup; `close().await` confirms reaping.
/// Cancelling `next_record` preserves any pending cursor anchor validation.
/// Diagnostics are a live snapshot until the stream finishes or closes.
/// Closing retains an already observed process failure and reports incomplete drainage.
pub struct JournalStream {
    output: LogOutput,
    cursor: Option<String>,
    allow_no_match: bool,
}

/// Read diagnostics while another task is waiting for the next journal record.
#[derive(Clone)]
pub struct JournalDiagnostics(Arc<Mutex<Diagnostics>>);
impl JournalDiagnostics {
    pub fn snapshot(&self) -> (String, bool) {
        let state = self.0.lock().expect("diagnostics lock poisoned");
        (state.text(), state.truncated)
    }
}

impl JournalStream {
    pub fn diagnostics_handle(&self) -> JournalDiagnostics {
        JournalDiagnostics(self.output.diagnostics.clone())
    }
    pub fn pid(&self) -> u32 {
        self.output.pid
    }
    pub fn diagnostics(&self) -> String {
        self.output.diagnostics()
    }
    pub fn diagnostics_truncated(&self) -> bool {
        self.output.diagnostics_truncated()
    }
    pub async fn close(&mut self) -> crate::Result<()> {
        Ok(self.close_raw().await?)
    }

    pub async fn next_record(&mut self) -> crate::Result<Option<JournalRecord>> {
        Ok(self.next_raw().await?)
    }

    // Bindings need the original process status and command for their typed errors.
    #[doc(hidden)]
    pub async fn close_raw(&mut self) -> Result<()> {
        self.output.close().await
    }

    #[doc(hidden)]
    pub async fn next_raw(&mut self) -> Result<Option<JournalRecord>> {
        if let Some(cursor) = self.cursor.clone() {
            let anchor = self.read_record().await?;
            ensure!(
                anchor
                    .as_ref()
                    .is_some_and(|anchor| anchor.cursor() == cursor),
                JournalCursorError { cursor }
            );
            self.cursor = None;
        }
        self.read_record().await
    }
    async fn read_record(&mut self) -> Result<Option<JournalRecord>> {
        let line = match self.output.next_line().await {
            Ok(line) => {
                self.allow_no_match = false;
                line
            }
            Err(error)
                if self.allow_no_match
                    && error
                        .downcast_ref::<LogProcessError>()
                        .is_some_and(|error| {
                            error.returncode == 1
                                && error.diagnostics.is_empty()
                                && !error.diagnostics_truncated
                        }) =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        line.map(|line| {
            let fields = serde_json::from_slice(&line).context("invalid journalctl JSON record")?;
            Ok(JournalRecord::from_fields(fields)?)
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn cancelled_read_after_anchor_does_not_validate_it_twice() -> Result<()> {
        let (sender, lines) = mpsc::channel(1);
        let mut stream = JournalStream {
            output: LogOutput {
                pid: 0,
                lines,
                stop: None,
                task: None,
                diagnostics: Arc::default(),
            },
            cursor: Some("anchor".into()),
            allow_no_match: false,
        };
        sender
            .send(br#"{"__CURSOR":"anchor","__REALTIME_TIMESTAMP":"1"}"#.to_vec())
            .await?;
        let mut pending = Box::pin(stream.next_record());
        assert!(futures::poll!(&mut pending).is_pending());
        drop(pending);
        sender
            .send(br#"{"__CURSOR":"next","__REALTIME_TIMESTAMP":"2"}"#.to_vec())
            .await?;
        assert_eq!(stream.next_record().await?.unwrap().cursor(), "next");
        drop(sender);
        assert!(stream.next_record().await?.is_none());
        Ok(())
    }
}

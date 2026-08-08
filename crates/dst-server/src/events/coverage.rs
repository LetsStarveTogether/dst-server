//! Low-frequency observer health shared by the Room publisher and journal reader.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::driver::TelemetryProfile;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TelemetryStatus {
    Disabled,
    Active,
    Degraded,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Capability {
    Disabled,
    Active,
    Unsupported,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Fault {
    CallbackFailed,
    EncodingFailed,
    EventTooLarge,
    InstallationFailed,
    QueueFull,
    ScheduleFailed,
    WriteFailed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LastError {
    pub(crate) stage: String,
    pub(crate) message: Fault,
    pub(crate) count: u64,
    pub(crate) revision: u64,
}

/// Project only telemetry fields from the game's health response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureHealth {
    pub(crate) profile: TelemetryProfile,
    pub(crate) telemetry_status: TelemetryStatus,
    pub(crate) capabilities: BTreeMap<String, Capability>,
    pub(crate) faults: BTreeMap<String, Fault>,
    pub revision: u64,
    pub errors: u64,
    pub play_queue_dropped: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) last_error: Option<LastError>,
}

impl CaptureHealth {
    pub fn from_game(value: &Value) -> Option<Self> {
        let last_error = value.get("last_error")?;
        if !last_error.is_null() && !last_error.is_object() {
            return None;
        }
        Self::deserialize(value).ok()
    }

    pub fn degraded(&self) -> bool {
        matches!(
            self.telemetry_status,
            TelemetryStatus::Degraded | TelemetryStatus::Failed
        ) || !self.faults.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardLoss {
    pub telemetry_gaps: u64,
    pub invalid_telemetry: u64,
    pub generation_rejected: u64,
    pub sequence_rejected: u64,
    pub reply_dropped: u64,
    pub relay_dropped: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomLoss {
    pub stdout_dropped: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageBody {
    pub requested_profile: TelemetryProfile,
    #[serde(flatten)]
    pub health: CaptureHealth,
    pub shard_loss: ShardLoss,
    pub room_loss: RoomLoss,
}

impl CoverageBody {
    /// Serde can also accept positional arrays for structs. History needs the writer's exact JSON shape.
    pub(crate) fn from_record(value: &Value) -> Option<Self> {
        Self::deserialize(value)
            .ok()
            .filter(|body| json!(body) == *value)
    }

    pub fn valid(value: &Value) -> bool {
        Self::from_record(value).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_game_health_allows_extra_fields_and_history_requires_named_fields() {
        let mut body = json!({
            "requested_profile": "off", "profile": "off", "telemetry_status": "disabled",
            "capabilities": {}, "faults": {}, "revision": 0, "errors": 0,
            "play_queue_dropped": 0, "last_error": null,
            "shard_loss": ShardLoss::default(), "room_loss": RoomLoss::default(),
        });
        assert!(CoverageBody::from_record(&body).is_some());
        body["control_ready"] = true.into();
        assert!(CaptureHealth::from_game(&body).is_some());
        assert!(!CoverageBody::valid(&body));
        body.as_object_mut().unwrap().remove("control_ready");
        body["room_loss"] = json!([0]);
        assert!(CoverageBody::from_record(&body).is_none());
    }
}

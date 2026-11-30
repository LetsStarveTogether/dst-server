//! The room and its supervisor publish one status document to local clients.
use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    model::{Phase, RoomStatus},
    mods::monitor::Check,
    policy::{ModMaintenance, Policy, PolicyState, ScheduleState},
    recovery::{self, ClosedReason},
};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ControlStatus {
    pub policy: Policy,
    pub schedule: ScheduleState,
    pub maintenance: ModMaintenance,
    pub recovery: RecoveryStatus,
}

/// Readers can observe a 0.6 rollback while the old Agent finishes it.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RecoveryStatus {
    pub closed: Option<ClosedReason>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

impl ControlStatus {
    pub fn from_document(document: Map<String, Value>) -> Result<Self> {
        let policy = Policy::from_document(&document)?;
        let recovery = match document.get("recovery") {
            Some(old) if old.get("phase").is_none() => recovery::legacy_status(old)?,
            _ => serde_json::to_value(recovery::decode(&document)?)?,
        };
        Ok(Self {
            schedule: policy.schedule_at(Utc::now())?,
            policy,
            maintenance: PolicyState::from_document(&document)?.mods,
            recovery: serde_json::from_value(recovery)?,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct GameStatus {
    #[serde(flatten)]
    pub room: RoomStatus,
    pub agent: AgentStatus,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct AgentStatus {
    #[serde(flatten)]
    pub control: ControlStatus,
    pub ready: bool,
    pub requires_container_restart: bool,
    pub error: Option<String>,
    pub mod_check: Check,
    pub telemetry: Value,
}

impl GameStatus {
    pub fn ready_for_schedule(&self) -> bool {
        let shards = &self.room.shards;
        self.agent.ready
            && !self.agent.requires_container_restart
            && !shards.is_empty()
            && if self.agent.control.schedule.open {
                self.room.phase == Phase::Running && shards.iter().all(|s| s.readiness.ready())
            } else {
                self.room.phase == Phase::Stopped
                    && shards.iter().all(|s| !s.readiness.process_running)
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn readers_see_legacy_recovery_and_writers_preserve_a_spent_rollback() {
        let old_target = json!({"snapshot_id":52,"phase":"ready","shards":{
            "Master":{"session_id":"D6BBA545D6BBA545","snapshot_id":52,
                "world_file":"session/D6BBA545D6BBA545/0000000052"}
        }});
        for (record, upgraded_recovery) in [
            (
                json!({"restarts_used":2,"target":old_target,"last_failure":{"attempt_id":"old"}}),
                json!({"phase":"used", "shards":["Master"]}),
            ),
            (json!({"used":true}), json!({"phase":"used"})),
        ] {
            let mut document = Map::from_iter([
                ("recovery".into(), record.clone()),
                ("agent_run".into(), json!({"active":false})),
                ("room_name".into(), json!("001")),
            ]);
            let before = ControlStatus::from_document(document.clone()).unwrap();
            let public = serde_json::to_value(before.recovery).unwrap();
            for (key, value) in record.as_object().unwrap() {
                assert_eq!(&public[key], value);
            }
            recovery::upgrade(&mut document).unwrap();
            assert_eq!(document["recovery"], upgraded_recovery);
            assert_eq!(document["room_name"], "001");
            assert!(!document.contains_key("agent_run"));
            let upgraded = document.clone();
            recovery::upgrade(&mut document).unwrap();
            assert_eq!(document, upgraded);
        }
    }
}

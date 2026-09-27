//! The room and its supervisor publish one status document to local clients.
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub(crate) use crate::room::TelemetryStats;
use crate::{
    model::{Phase, RoomStatus},
    mods::monitor::Check,
    policy::{ModMaintenance, Policy, PolicyState, ScheduleState},
    recovery::{self, ClosedReason, RecoveryState},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlStatus {
    pub policy: Policy,
    pub schedule: ScheduleState,
    pub maintenance: ModMaintenance,
    pub recovery: RecoveryStatus,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecoveryStatus {
    pub closed: Option<ClosedReason>,
    #[serde(flatten)]
    pub details: RecoveryDetails,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, try_from = "RecoveryState")]
pub enum RecoveryDetails {
    State(RecoveryState),
    /// Only a Host reading an older room from disk can produce this variant.
    Legacy(Box<recovery::LegacyRecovery>),
    Withheld {},
}

impl TryFrom<RecoveryState> for RecoveryDetails {
    type Error = anyhow::Error;

    fn try_from(state: RecoveryState) -> Result<Self> {
        state.validate()?;
        Ok(Self::State(state))
    }
}

impl ControlStatus {
    pub fn from_document(document: &Map<String, Value>, now: DateTime<Utc>) -> Result<Self> {
        let policy = Policy::from_document(document)?;
        let recovery = match document.get("recovery") {
            Some(old) if old.get("phase").is_none() => {
                let (closed, record) = recovery::legacy_status(old)?;
                RecoveryStatus {
                    closed,
                    details: RecoveryDetails::Legacy(Box::new(record)),
                }
            }
            _ => RecoveryStatus {
                closed: None,
                details: RecoveryDetails::State(recovery::decode(document)?),
            },
        };
        Ok(Self {
            schedule: policy.schedule_at(now)?,
            policy,
            maintenance: PolicyState::from_document(document)?.mods,
            recovery,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GameStatus {
    #[serde(flatten)]
    pub room: RoomStatus,
    pub agent: AgentStatus,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentStatus {
    #[serde(flatten)]
    pub control: ControlStatus,
    pub ready: bool,
    pub requires_container_restart: bool,
    pub error: Option<String>,
    pub mod_check: Check,
    pub telemetry: TelemetryStats,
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
    fn agent_status_rejects_malformed_recovery_instead_of_treating_it_as_legacy() {
        for malformed in [
            json!({"phase":"pinned"}),
            json!({"phase":"unknown"}),
            json!({"phase":"observed", "files":{}}),
            json!({"phase":"observed","files":{"Master":{
                "session_id":"SESSION","world_file":"session/SESSION/0000000002","sha256":"bad"
            }}}),
            json!({"phase":"confirmed","rollback_before":3,"files":{"Master":{
                "session_id":"SESSION","world_file":"session/SESSION/0000000002"
            }}}),
            json!({"phase":"clear","target":{}}),
            json!({"restarts_used":1}),
        ] {
            assert!(serde_json::from_value::<RecoveryStatus>(malformed).is_err());
        }
    }

    #[test]
    fn game_status_round_trips_workshop_targets() -> Result<()> {
        use crate::{
            model::ShardStatus,
            mods::{UpdateTarget, monitor::Versions},
        };

        let id = 2_189_004_162;
        let now = Utc::now();
        let mut control = ControlStatus::from_document(&Map::new(), now)?;
        control.maintenance.enter_pending();
        control.maintenance.targets.insert(
            id,
            UpdateTarget {
                version: "2.0".into(),
                shards: ["Master".into()].into(),
            },
        );
        let versions = Versions {
            loaded: [("Master".into(), "1.0".into())].into(),
            declared: Some("2.0".into()),
        };
        let mod_check = Check {
            checked_at: Some(now),
            targets: control.maintenance.targets.clone(),
            versions: [(id, versions)].into(),
            ..Default::default()
        };
        let status = GameStatus {
            room: RoomStatus {
                phase: Phase::Stopped,
                master: "Master".into(),
                shards: vec![ShardStatus {
                    name: "Master".into(),
                    is_master: true,
                    phase: Phase::Stopped,
                    pid: None,
                    identity: None,
                    readiness: Default::default(),
                    error: None,
                }],
                operations: Default::default(),
                error: None,
            },
            agent: AgentStatus {
                control,
                ready: true,
                requires_container_restart: false,
                error: None,
                mod_check,
                telemetry: Default::default(),
            },
        };
        let decoded: GameStatus = serde_json::from_value(serde_json::to_value(&status)?)?;
        assert_eq!(decoded.room, status.room);
        assert_eq!(
            decoded.agent.control.maintenance,
            status.agent.control.maintenance
        );
        assert_eq!(
            decoded.agent.mod_check.targets,
            status.agent.mod_check.targets
        );
        assert_eq!(
            decoded.agent.mod_check.versions[&id].loaded["Master"],
            "1.0"
        );
        Ok(())
    }

    #[test]
    fn maintenance_requires_unique_canonical_workshop_ids() -> Result<()> {
        let target = json!({"version":"2.0","shards":["Master"]});
        let parse = |key: &str| {
            let input = format!(
                r#"{{
                "phase":{{"state":"pending"}},"attempts":0,"manual":false,"resume_game":true,
                "targets":{{"1":{target},"{key}":{target}}}
            }}"#
            );
            serde_json::from_str::<ModMaintenance>(&input)
        };
        assert!(
            parse("18446744073709551615")?
                .targets
                .contains_key(&u64::MAX)
        );
        for key in ["0", "1", "01", "+1", "-1", "18446744073709551616"] {
            assert!(parse(key).is_err(), "accepted Workshop ID {key}");
        }
        Ok(())
    }
}

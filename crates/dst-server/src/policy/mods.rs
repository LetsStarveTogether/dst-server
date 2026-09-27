//! Mod maintenance state machine, retry budget, and restart countdown messages.

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Deserializer, Serialize, de};

use super::{
    Action, AnnouncementPurpose, Inputs, MOD_ATTEMPTS, MOD_RETRY_DELAY, MOD_UPDATE_TEMPLATE,
    StopReason, countdown::format_when,
};
use crate::{
    files::{RoomLock, state_section},
    mods::UpdateTargets,
    settings::workshop_id,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModMaintenance {
    pub phase: ModPhase,
    pub attempts: u8,
    pub manual: bool,
    pub resume_game: bool,
    #[serde(deserialize_with = "deserialize_targets")]
    pub targets: UpdateTargets,
    pub error: Option<String>,
    pub origin: Option<ModOrigin>,
}

// Flattening ControlStatus buffers JSON keys as strings without serde_json's numeric conversion.
fn deserialize_targets<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<UpdateTargets, D::Error> {
    struct Targets;

    impl<'de> de::Visitor<'de> for Targets {
        type Value = UpdateTargets;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map of Workshop IDs to Mod update targets")
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<UpdateTargets, A::Error> {
            let mut targets = UpdateTargets::new();
            while let Some(key) = map.next_key::<String>()? {
                let id = workshop_id(&key).map_err(de::Error::custom)?;
                if targets.insert(id, map.next_value()?).is_some() {
                    return Err(de::Error::custom("duplicate Workshop ID"));
                }
            }
            Ok(targets)
        }
    }

    deserializer.deserialize_map(Targets)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModSource {
    Rpc,
    Manual,
    ModAuto,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModOrigin {
    pub operation_id: String,
    pub source: ModSource,
}

impl ModOrigin {
    pub(crate) fn new(source: ModSource) -> Self {
        Self {
            operation_id: ulid::Ulid::generate().to_string(),
            source,
        }
    }
}

impl Default for ModMaintenance {
    fn default() -> Self {
        Self {
            phase: ModPhase::Idle,
            attempts: 0,
            manual: false,
            resume_game: true,
            targets: Default::default(),
            error: None,
            origin: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModPhase {
    #[default]
    Idle,
    Pending,
    Announcing {
        deadline: DateTime<Utc>,
        next_notice: DateTime<Utc>,
    },
    Stopping,
    Updating,
    Verifying,
    Retry {
        not_before: DateTime<Utc>,
    },
    Failed,
}

impl ModMaintenance {
    pub(super) fn is_idle(&self) -> bool {
        self.phase == ModPhase::Idle
    }

    pub(crate) fn queue_offline(room: &mut RoomLock, resume_game: bool) -> Result<()> {
        Self::update_offline(room, |mods| mods.request(resume_game, None))
    }

    /// Offline writers own only the Mod section. The Agent still needs the old world identities.
    pub(crate) fn update_offline(
        room: &mut RoomLock,
        update: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        room.update_state(|document| {
            let policy_state = document
                .entry("policy_state")
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
                .context("invalid policy_state")?;
            let mut mods: Self = state_section(policy_state, "mods")?;
            mods.validate()?;
            update(&mut mods)?;
            mods.validate()?;
            if mods.is_idle() {
                policy_state.remove("mods");
                if policy_state.is_empty() {
                    document.remove("policy_state");
                }
            } else {
                policy_state.insert("mods".into(), serde_json::to_value(mods)?);
            }
            Ok(())
        })
    }

    pub(crate) fn require_game_start(&self) -> crate::model::Result<()> {
        use crate::model::{Error, ErrorCode};
        match self.phase {
            ModPhase::Idle | ModPhase::Verifying => Ok(()),
            ModPhase::Failed => Err(Error::new(ErrorCode::NotReady, "Mod maintenance failed")
                .with_details(serde_json::json!({"error": self.error}))),
            _ => Err(Error::new(
                ErrorCode::Busy,
                "room Mod maintenance is pending",
            )),
        }
    }

    pub(crate) fn enter_pending(&mut self) {
        self.phase = ModPhase::Pending;
        self.origin = Some(ModOrigin::new(ModSource::ModAuto));
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if let Some(origin) = &self.origin {
            ensure!(
                origin
                    .operation_id
                    .parse::<ulid::Ulid>()
                    .is_ok_and(|id| id.to_string() == origin.operation_id),
                "invalid policy_state.mods.origin.operation_id"
            );
        } else {
            ensure!(
                self.phase == ModPhase::Idle,
                "missing policy_state.mods.origin"
            );
        }
        crate::mods::validate_targets(&self.targets)?;
        ensure!(self.attempts <= MOD_ATTEMPTS, "mod retry budget is invalid");
        match self.phase {
            ModPhase::Idle => ensure!(
                self.attempts == 0 && self.targets.is_empty() && self.origin.is_none(),
                "idle mod state retains an unfinished update"
            ),
            ModPhase::Updating => {
                ensure!(self.attempts > 0, "running update has no reserved attempt")
            }
            ModPhase::Verifying => ensure!(
                self.attempts > 0 && !self.targets.is_empty(),
                "Mod verification has no attempted target"
            ),
            ModPhase::Retry { .. } => ensure!(
                (1..MOD_ATTEMPTS).contains(&self.attempts),
                "retry state has no remaining attempts"
            ),
            ModPhase::Failed => ensure!(
                self.attempts == MOD_ATTEMPTS,
                "failed mod state has an incomplete budget"
            ),
            ModPhase::Announcing {
                deadline,
                next_notice,
            } => ensure!(next_notice <= deadline, "mod countdown is invalid"),
            _ => {}
        }
        Ok(())
    }

    pub(super) fn retry(&mut self, now: DateTime<Utc>, error: String) {
        self.error = Some(error);
        self.phase = if self.attempts >= MOD_ATTEMPTS {
            ModPhase::Failed
        } else {
            ModPhase::Retry {
                not_before: now + TimeDelta::seconds(MOD_RETRY_DELAY.as_secs() as i64),
            }
        };
    }

    pub(crate) fn request(&mut self, resume_game: bool, rpc_id: Option<&str>) -> Result<()> {
        // A repeated offline Host request resumes the same pending service start.
        if rpc_id.is_none()
            && self.phase == ModPhase::Pending
            && self.manual
            && self.resume_game == resume_game
        {
            return Ok(());
        }
        self.require_manual_update()?;
        *self = Self {
            phase: ModPhase::Pending,
            manual: true,
            resume_game,
            origin: Some(match rpc_id {
                Some(id) => ModOrigin {
                    operation_id: id.into(),
                    source: ModSource::Rpc,
                },
                None => ModOrigin::new(ModSource::Manual),
            }),
            targets: std::mem::take(&mut self.targets),
            ..Self::default()
        };
        Ok(())
    }

    pub(crate) fn require_manual_update(&self) -> crate::model::Result<()> {
        let busy = match self.phase {
            ModPhase::Updating => true,
            ModPhase::Idle | ModPhase::Verifying | ModPhase::Failed => false,
            _ => self.manual,
        };
        if busy {
            return Err(crate::model::Error::new(
                crate::model::ErrorCode::Busy,
                "Mod maintenance is already pending",
            ));
        }
        Ok(())
    }

    pub(crate) fn action(&mut self, now: DateTime<Utc>, inputs: &Inputs) -> Result<Option<Action>> {
        match self.phase {
            ModPhase::Idle | ModPhase::Updating | ModPhase::Verifying | ModPhase::Failed => {
                return Ok(None);
            }
            ModPhase::Retry { not_before } if now < not_before => return Ok(None),
            ModPhase::Announcing {
                deadline,
                next_notice,
            } if inputs.game_running => {
                if now >= deadline {
                    self.phase = ModPhase::Stopping;
                    return Ok(Some(Action::Stop {
                        reason: StopReason::ModUpdate,
                        message: Some(mod_message(0)),
                    }));
                }
                if now >= next_notice {
                    let seconds = (((deadline - now).num_milliseconds() + 999) / 1000).max(1);
                    self.phase = ModPhase::Announcing {
                        deadline,
                        next_notice: deadline - TimeDelta::seconds(((seconds + 29) / 30 - 1) * 30),
                    };
                    return Ok(Some(Action::Announce {
                        purpose: AnnouncementPurpose::ModUpdate,
                        message: mod_message(seconds),
                    }));
                }
                return Ok(None);
            }
            ModPhase::Stopping if inputs.game_running => {
                return Ok(Some(Action::Stop {
                    reason: StopReason::ModUpdate,
                    message: None,
                }));
            }
            _ => {}
        }
        if inputs.game_running {
            if !inputs.all_ready {
                return Ok(None);
            }
            self.phase = ModPhase::Announcing {
                deadline: now + TimeDelta::seconds(60),
                next_notice: now + TimeDelta::seconds(30),
            };
            return Ok(Some(Action::Announce {
                purpose: AnnouncementPurpose::ModUpdate,
                message: mod_message(60),
            }));
        }
        ensure!(
            self.attempts < MOD_ATTEMPTS,
            "mod update retry budget is exhausted"
        );
        self.attempts += 1;
        self.phase = ModPhase::Updating;
        Ok(Some(Action::UpdateMods {
            attempt: self.attempts,
        }))
    }
}

fn mod_message(seconds: i64) -> String {
    MOD_UPDATE_TEMPLATE.replace("{when}", &format_when(seconds as f64))
}

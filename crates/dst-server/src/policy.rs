//! Deterministic room policy decisions; the Agent owns execution and persistence.

mod countdown;
mod idle;
mod mods;
mod schedule;
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Local, TimeDelta, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::files::{RoomLock, RoomReader, put_section, state_section};

pub(crate) use countdown::next_notice;
pub use countdown::{countdown, render_countdown};
pub use idle::{ClosedActivity, IdleClock, Inputs, Presence};
pub use mods::{ModMaintenance, ModOrigin, ModPhase, ModSource};
pub use schedule::{DailyWindow, ScheduleState};

pub const CHECK_INTERVAL: Duration = Duration::from_secs(30);
pub const MOD_NOTICE_DELAY: Duration = Duration::from_secs(60);
pub const MOD_RETRY_DELAY: Duration = Duration::from_secs(300);
pub const MOD_ATTEMPTS: u8 = 3;
const CLOSING_NOTICE_MINUTES: i64 = 8;
pub(crate) const MOD_UPDATE_TEMPLATE: &str =
    "本房间{when}重启更新 MOD，预计耗时约 5 分钟，请提前安排游戏进度。";

pub(crate) fn decode(document: &Map<String, Value>) -> Result<(Policy, PolicyState)> {
    Ok((
        Policy::from_document(document)?,
        PolicyState::from_document(document)?,
    ))
}

crate::validation::object! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    #[serde(default)]
    pub struct Policy {
        pub timezone: String,
        pub schedule: Vec<DailyWindow>,
        pub mod_auto_update: bool,
        pub idle_regeneration: bool,
    }
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            timezone: "local".into(),
            schedule: Vec::new(),
            mod_auto_update: true,
            idle_regeneration: false,
        }
    }
}

impl Policy {
    pub(crate) const MAX_WINDOWS: usize = 1440;

    fn zone(&self) -> Result<Option<Tz>> {
        if self.timezone == "local" {
            Ok(None)
        } else {
            self.timezone
                .parse()
                .map(Some)
                .context("unknown IANA schedule timezone")
        }
    }

    pub fn validate(&self) -> Result<()> {
        self.zone()?;
        ensure!(
            self.schedule.len() <= Self::MAX_WINDOWS,
            "too many daily windows"
        );
        for window in &self.schedule {
            window.validate()?;
        }
        Ok(())
    }

    pub fn load(room: &RoomReader) -> Result<Self> {
        Self::from_document(&room.read_state()?)
    }

    pub(crate) fn from_document(document: &Map<String, Value>) -> Result<Self> {
        let invalid =
            || crate::settings::NativeFileIssue::new(crate::files::STATE_FILE, "invalid policy");
        let policy = state_section(document, "policy").with_context(invalid)?;
        Self::validate(&policy).with_context(invalid)?;
        Ok(policy)
    }

    pub fn save(&self, room: &mut RoomLock) -> Result<()> {
        self.validate()?;
        room.update_state(|document| self.write_to(document))
    }

    /// Only the room file omits defaults. Configuration and status expose the full policy.
    pub(crate) fn write_to(&self, document: &mut Map<String, Value>) -> Result<()> {
        let mut value = serde_json::to_value(self)?;
        let defaults = serde_json::to_value(Self::default())?;
        value
            .as_object_mut()
            .expect("policy object")
            .retain(|key, field| *field != defaults[key]);
        put_section(document, "policy", value);
        Ok(())
    }

    /// Ambiguous starts use their first occurrence, ambiguous ends their last.
    /// Missing local times advance to the first valid minute, including skipped dates.
    /// Thus a repeated DST hour belongs to one opening.
    pub fn schedule_at(&self, now: DateTime<Utc>) -> Result<ScheduleState> {
        self.validate()?;
        match self.zone()? {
            Some(zone) => schedule::schedule_in(&self.schedule, now, zone),
            None => schedule::schedule_in(&self.schedule, now, Local),
        }
    }

    /// Persist the returned state before executing its action. Repeated ticks do
    /// not consume a download attempt; only UpdateMods reserves an attempt.
    pub fn plan(
        &self,
        state: &mut PolicyState,
        now: DateTime<Utc>,
        inputs: &Inputs,
    ) -> Result<Plan> {
        state.validate()?;
        inputs.validate()?;
        let schedule = self.schedule_at(now)?;
        let clock_changed = state.clock_changed(now, inputs.previous_tick)?;
        let new_opening = schedule.opening_id.filter(|opening| {
            !clock_changed
                && state.current_opening != Some(*opening)
                && state
                    .last_opening
                    .is_none_or(|previous| *opening > previous)
        });
        state.current_opening = schedule.opening_id;
        if self.mod_auto_update
            && !inputs.mod_targets.is_empty()
            && state.mods.phase == ModPhase::Idle
        {
            state.mods.targets = inputs.mod_targets.clone();
            state.mods.enter_pending();
        }
        if let Some(opening) = new_opening {
            state.last_opening = Some(opening);
            if self.mod_auto_update && !inputs.game_running && state.mods.phase == ModPhase::Idle {
                state.mods.enter_pending();
            }
        }
        if !self.mod_auto_update
            && !state.mods.manual
            && !matches!(state.mods.phase, ModPhase::Updating)
            && !inputs.writes_in_progress
        {
            state.mods = ModMaintenance::default();
        }
        if clock_changed || !self.idle_regeneration {
            state.clock = IdleClock::default();
            state.closed_activity = None;
        }
        if self.idle_regeneration {
            state.clock.observe(now, inputs);
        }
        let mut plan = Plan {
            schedule,
            new_opening,
            action: None,
            fault: matches!(state.mods.phase, ModPhase::Failed)
                .then(|| "mod update failed after three attempts".into()),
        };

        if !plan.schedule.open {
            if matches!(
                state.mods.phase,
                ModPhase::Announcing { .. } | ModPhase::Stopping
            ) {
                state.mods.phase = ModPhase::Pending;
            }
            if inputs.game_running && !inputs.writes_in_progress {
                plan.action = Some(Action::Stop {
                    reason: StopReason::Schedule,
                    message: None,
                });
            } else if state.mods.manual && !inputs.busy && !inputs.writes_in_progress {
                plan.action = state.mods.action(now, inputs)?;
            }
            return Ok(plan);
        }
        if inputs.writes_in_progress || inputs.faulted && !state.mods.manual {
            return Ok(plan);
        }
        if matches!(state.mods.phase, ModPhase::Failed) {
            if inputs.game_running {
                plan.action = Some(Action::Stop {
                    reason: StopReason::ModFailure,
                    message: None,
                });
            }
            return Ok(plan);
        }

        if state.mods.require_game_start().is_err() {
            let closing_soon = !state.mods.manual
                && plan.schedule.next_change.is_some_and(|close| {
                    close - now <= TimeDelta::seconds(MOD_NOTICE_DELAY.as_secs() as i64)
                });
            if closing_soon {
                if matches!(state.mods.phase, ModPhase::Announcing { .. }) {
                    state.mods.phase = ModPhase::Pending;
                }
                if !inputs.busy {
                    plan.action = self.closing_notice(state, now, inputs, &plan.schedule)?;
                }
            } else if !inputs.busy {
                plan.action = state.mods.action(now, inputs)?;
            }
            return Ok(plan);
        }
        if inputs.busy || inputs.faulted {
            return Ok(plan);
        }
        if !inputs.game_running {
            plan.action = Some(Action::Start);
            return Ok(plan);
        }

        if state.mods.phase == ModPhase::Idle
            && let Some((activity, day)) = state.clock.regeneration_due(now, inputs)
        {
            plan.action = Some(Action::Regenerate {
                expected_sessions: activity.sessions.clone(),
                idle_since: activity.last_active_at,
                world_day: day,
                retention_seconds: retention(day).num_seconds(),
            });
            return Ok(plan);
        }
        plan.action = self.closing_notice(state, now, inputs, &plan.schedule)?;
        Ok(plan)
    }

    fn closing_notice(
        &self,
        state: &mut PolicyState,
        now: DateTime<Utc>,
        inputs: &Inputs,
        schedule: &ScheduleState,
    ) -> Result<Option<Action>> {
        let Some(close) = schedule.next_change else {
            return Ok(None);
        };
        let remaining = close.signed_duration_since(now);
        let minutes = (remaining.num_seconds() + 59) / 60;
        if !inputs.game_running
            || !inputs.all_ready
            || !(1..=CLOSING_NOTICE_MINUTES).contains(&minutes)
        {
            return Ok(None);
        }
        let notice = ClosingNotice { close, minutes };
        if state.last_closing_notice.as_ref() == Some(&notice) {
            return Ok(None);
        }
        let next = self.schedule_at(close)?.next_change;
        let zone = self.zone()?;
        let opening = next
            .map(|time| {
                let time = match zone {
                    Some(zone) => time.with_timezone(&zone).time(),
                    None => time.with_timezone(&Local).time(),
                };
                format!("下次开放时间：{}。", time.format("%H:%M"))
            })
            .unwrap_or_default();
        state.last_closing_notice = Some(notice);
        Ok(Some(Action::Announce {
            purpose: AnnouncementPurpose::Schedule,
            message: format!(
                "本房间将在约 {minutes} 分钟后定时关闭，请提前安排游戏进度。{opening}"
            ),
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClosingNotice {
    close: DateTime<Utc>,
    minutes: i64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct LegacyActivity {
    sessions: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyState {
    // Older files kept schedule deduplication across Agent restarts.
    #[serde(skip_serializing)]
    pub current_opening: Option<DateTime<Utc>>,
    #[serde(skip_serializing)]
    pub last_opening: Option<DateTime<Utc>>,
    #[serde(skip_serializing)]
    pub(crate) last_closing_notice: Option<ClosingNotice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_activity: Option<ClosedActivity>,
    #[serde(skip)]
    pub clock: IdleClock,
    // Older Agents stored the last poll here without a final observation from the game.
    #[serde(default, rename = "activity", skip_serializing)]
    legacy_activity: Option<LegacyActivity>,
    #[serde(default, skip_serializing_if = "ModMaintenance::is_idle")]
    pub mods: ModMaintenance,
}

impl PolicyState {
    pub fn validate(&self) -> Result<()> {
        self.mods.validate()?;
        if let Some(activity) = &self.closed_activity {
            ensure!(
                !activity.sessions.is_empty()
                    && activity
                        .sessions
                        .iter()
                        .all(|(name, session)| !name.is_empty() && !session.is_empty()),
                "closed activity is missing its shard or world identity"
            );
        }
        Ok(())
    }

    pub fn load(room: &RoomReader) -> Result<Self> {
        Self::from_document(&room.read_state()?)
    }

    pub(crate) fn from_document(document: &Map<String, Value>) -> Result<Self> {
        let state = state_section(document, "policy_state")?;
        Self::validate(&state)?;
        Ok(state)
    }

    pub fn save(&self, room: &mut RoomLock) -> Result<()> {
        room.update_state(|document| self.write_to(document))
    }

    pub(crate) fn write_to(&self, document: &mut Map<String, Value>) -> Result<()> {
        self.validate()?;
        put_section(document, "policy_state", serde_json::to_value(self)?);
        Ok(())
    }

    pub(crate) fn recorded_session(&self, shard: &str) -> Option<&str> {
        self.closed_activity
            .as_ref()
            .and_then(|activity| activity.sessions.get(shard))
            .or_else(|| self.legacy_activity.as_ref()?.sessions.get(shard))
            .map(String::as_str)
    }

    pub(crate) fn has_legacy_activity(&self) -> bool {
        self.legacy_activity.is_some()
    }

    /// Invoke after startup cleanup confirms no previous updater is still writing.
    pub fn resume_after_restart(&mut self, now: DateTime<Utc>) -> Result<()> {
        self.validate()?;
        match self.mods.phase {
            ModPhase::Updating => {
                self.finish_mod_update(now, Err("previous mod update was interrupted".into()))?;
            }
            // A successful download already fulfilled the previous Agent's request to exit.
            ModPhase::Verifying => self.mods.resume_game = true,
            _ => {}
        }
        Ok(())
    }

    pub fn queue_mod_update(&mut self, resume_game: bool) -> Result<()> {
        self.mods.request(resume_game, None)
    }

    pub fn finish_mod_update(
        &mut self,
        now: DateTime<Utc>,
        outcome: std::result::Result<(), String>,
    ) -> Result<()> {
        ensure!(
            matches!(self.mods.phase, ModPhase::Updating),
            "no mod update is running"
        );
        match outcome {
            Ok(()) if !self.mods.targets.is_empty() => {
                self.mods.phase = ModPhase::Verifying;
                self.mods.error = None;
            }
            Ok(()) => {
                self.mods = ModMaintenance::default();
            }
            Err(error) => {
                self.mods.retry(now, error);
            }
        }
        Ok(())
    }

    /// An empty result completes the event; retries retain its complete target table.
    pub fn verify_mod_update(
        &mut self,
        now: DateTime<Utc>,
        outcome: std::result::Result<crate::mods::UpdateTargets, String>,
    ) -> Result<()> {
        ensure!(
            self.mods.phase == ModPhase::Verifying,
            "no Mod update awaits verification"
        );
        match outcome {
            Ok(targets) if targets.is_empty() => self.mods = ModMaintenance::default(),
            Ok(targets) => {
                crate::mods::validate_targets(&targets)?;
                self.mods.targets = targets;
                self.mods.retry(
                    now,
                    "download completed but loaded Mod versions still differ".into(),
                );
            }
            Err(error) => self.mods.error = Some(error),
        }
        Ok(())
    }

    fn clock_changed(
        &mut self,
        now: DateTime<Utc>,
        previous_tick: Option<(DateTime<Utc>, Duration)>,
    ) -> Result<bool> {
        let Some((previous, monotonic)) = previous_tick else {
            return Ok(false);
        };
        let elapsed = now - previous;
        let monotonic =
            TimeDelta::from_std(monotonic).context("monotonic interval is out of range")?;
        let skew = elapsed
            .checked_sub(&monotonic)
            .context("clock skew is out of range")?;
        let tolerance = TimeDelta::seconds(CHECK_INTERVAL.as_secs() as i64);
        if elapsed >= TimeDelta::zero() && (-tolerance..=tolerance).contains(&skew) {
            return Ok(false);
        }
        match &mut self.mods.phase {
            ModPhase::Announcing {
                deadline,
                next_notice,
            } => {
                *deadline = deadline
                    .checked_add_signed(skew)
                    .context("mod countdown is out of range")?;
                *next_notice = next_notice
                    .checked_add_signed(skew)
                    .context("mod countdown is out of range")?;
            }
            ModPhase::Retry { not_before } => {
                *not_before = not_before
                    .checked_add_signed(skew)
                    .context("mod retry is out of range")?
            }
            _ => {}
        }
        Ok(true)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub schedule: ScheduleState,
    pub new_opening: Option<DateTime<Utc>>,
    pub action: Option<Action>,
    pub fault: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Start,
    Stop {
        reason: StopReason,
        message: Option<String>,
    },
    Announce {
        purpose: AnnouncementPurpose,
        message: String,
    },
    UpdateMods {
        attempt: u8,
    },
    Regenerate {
        expected_sessions: BTreeMap<String, String>,
        idle_since: DateTime<Utc>,
        world_day: u64,
        retention_seconds: i64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnouncementPurpose {
    Schedule,
    ModUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Schedule,
    ModUpdate,
    ModFailure,
}

pub fn retention(day: u64) -> TimeDelta {
    TimeDelta::hours(match day {
        0..=8 => 6,
        9..=30 => 24,
        31..=70 => 36,
        71..=280 => 72,
        _ => 168,
    })
}

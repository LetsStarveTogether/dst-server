//! Deterministic room policy decisions; the Agent owns execution and persistence.

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use chrono::{
    DateTime, Days, Local, LocalResult, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Timelike,
    Utc,
};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

use crate::{
    files::{RoomLock, RoomReader, state_section},
    model::Countdown,
};

pub const CHECK_INTERVAL: Duration = Duration::from_secs(30);
pub const MOD_NOTICE_DELAY: Duration = Duration::from_secs(60);
pub const MOD_RETRY_DELAY: Duration = Duration::from_secs(300);
pub const MOD_ATTEMPTS: u8 = 3;
const CLOSING_NOTICE_MINUTES: i64 = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyWindow {
    #[serde(with = "minute_time")]
    pub start: NaiveTime,
    #[serde(with = "minute_time")]
    pub end: NaiveTime,
}

impl DailyWindow {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.start != self.end,
            "daily window endpoints must differ; use an empty schedule for all day"
        );
        ensure!(
            [self.start, self.end]
                .iter()
                .all(|time| time.second() == 0 && time.nanosecond() == 0),
            "daily windows require minute precision"
        );
        Ok(())
    }
}

mod minute_time {
    use super::*;

    pub fn serialize<S: serde::Serializer>(
        time: &NaiveTime,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        if time.second() != 0 || time.nanosecond() != 0 {
            return Err(serde::ser::Error::custom(
                "daily windows require minute precision",
            ));
        }
        serializer.serialize_str(&time.format("%H:%M").to_string())
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<NaiveTime, D::Error> {
        let value = String::deserialize(deserializer)?;
        NaiveTime::parse_from_str(&value, "%H:%M")
            .map_err(|_| serde::de::Error::custom("daily window time must be HH:MM"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub timezone: String,
    pub schedule: Vec<DailyWindow>,
    pub mod_auto_update: bool,
    pub idle_regeneration: bool,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleState {
    pub open: bool,
    /// The UTC start of the merged opening; None means continuously open.
    pub opening_id: Option<DateTime<Utc>>,
    pub next_change: Option<DateTime<Utc>>,
}

impl Policy {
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
        ensure!(self.schedule.len() <= 1440, "too many daily windows");
        for window in &self.schedule {
            window.validate()?;
        }
        Ok(())
    }

    pub fn load(room: &RoomReader) -> Result<Self> {
        Self::from_document(&room.read_state()?)
    }

    pub(crate) fn from_document(document: &serde_json::Map<String, Value>) -> Result<Self> {
        let invalid =
            || crate::settings::NativeFileIssue::new(crate::files::STATE_FILE, "invalid policy");
        let policy = state_section(document, "policy").with_context(invalid)?;
        Self::validate(&policy).with_context(invalid)?;
        Ok(policy)
    }

    pub fn save(&self, room: &mut RoomLock) -> Result<()> {
        self.validate()?;
        room.update_state(|control| {
            control.insert("policy".into(), serde_json::to_value(self)?);
            Ok(())
        })
    }

    /// Ambiguous starts use their first occurrence, ambiguous ends their last.
    /// Missing local times advance to the first valid minute, including skipped dates.
    /// Thus a repeated DST hour belongs to one opening and one recovery opportunity.
    pub fn schedule_at(&self, now: DateTime<Utc>) -> Result<ScheduleState> {
        self.validate()?;
        match self.zone()? {
            Some(zone) => self.schedule_in(now, zone),
            None => self.schedule_in(now, Local),
        }
    }

    fn schedule_in(&self, now: DateTime<Utc>, zone: impl TimeZone) -> Result<ScheduleState> {
        let windows = merged_minutes(&self.schedule);
        if windows.is_empty() || windows == [(0, 1440)] {
            return Ok(ScheduleState {
                open: true,
                opening_id: None,
                next_change: None,
            });
        }
        let today = now.with_timezone(&zone).date_naive();
        let mut intervals = Vec::new();
        for offset in -2_i64..=3 {
            let date = today
                .checked_add_signed(TimeDelta::days(offset))
                .context("schedule date is out of range")?;
            for &(start, end) in &windows {
                let start_local = date
                    .and_hms_opt(start / 60, start % 60, 0)
                    .context("invalid window start")?;
                let end_date = if end <= start || end == 1440 {
                    date.checked_add_days(Days::new(1))
                        .context("schedule date is out of range")?
                } else {
                    date
                };
                let end_minute = end % 1440;
                let end_local = end_date
                    .and_hms_opt(end_minute / 60, end_minute % 60, 0)
                    .context("invalid window end")?;
                let start = resolve_local(&zone, start_local, false)?;
                let end = resolve_local(&zone, end_local, true)?;
                if start < end {
                    intervals.push((start, end));
                }
            }
        }
        intervals.sort_unstable();
        let mut merged: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
        for (start, end) in intervals {
            if let Some(previous) = merged.last_mut()
                && start <= previous.1
            {
                previous.1 = previous.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        for (start, end) in merged {
            if start <= now && now < end {
                return Ok(ScheduleState {
                    open: true,
                    opening_id: Some(start),
                    next_change: Some(end),
                });
            }
            if start > now {
                return Ok(ScheduleState {
                    open: false,
                    opening_id: None,
                    next_change: Some(start),
                });
            }
        }
        bail!("cannot determine the next schedule boundary")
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

fn merged_minutes(windows: &[DailyWindow]) -> Vec<(u32, u32)> {
    let mut ranges = Vec::new();
    for window in windows {
        let start = window.start.hour() * 60 + window.start.minute();
        let end = window.end.hour() * 60 + window.end.minute();
        if start < end {
            ranges.push((start, end));
        } else {
            ranges.extend([(start, 1440), (0, end)]);
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (start, end) in ranges {
        if start == end {
            continue;
        }
        if let Some(previous) = merged.last_mut()
            && start <= previous.1
        {
            previous.1 = previous.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    // Join the two sides of midnight into the same named opening.
    if merged.len() > 1 && merged[0].0 == 0 && merged.last().is_some_and(|range| range.1 == 1440) {
        let end = merged.remove(0).1;
        merged.last_mut().unwrap().1 = end;
    }
    merged
}

fn resolve_local(zone: &impl TimeZone, local: NaiveDateTime, end: bool) -> Result<DateTime<Utc>> {
    // IANA includes a whole skipped civil date (for example Pacific/Apia).
    for minute in 0..=1440 {
        let candidate = local
            .checked_add_signed(TimeDelta::minutes(minute))
            .context("schedule date is out of range")?;
        match zone.from_local_datetime(&candidate) {
            LocalResult::Single(value) => return Ok(value.with_timezone(&Utc)),
            LocalResult::Ambiguous(first, second) => {
                return Ok(if end {
                    first.max(second)
                } else {
                    first.min(second)
                }
                .with_timezone(&Utc));
            }
            LocalResult::None => {}
        }
    }
    bail!("cannot resolve local schedule boundary")
}

#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub game_running: bool,
    pub all_ready: bool,
    pub clean_stop_in_progress: bool,
    pub busy: bool,
    pub writes_in_progress: bool,
    pub faulted: bool,
    pub mod_targets: crate::mods::UpdateTargets,
    pub expected_shards: Vec<String>,
    pub presence: BTreeMap<String, Presence>,
    pub master_day: Option<u64>,
    /// The previous tick's wall time and the monotonic time elapsed since that tick.
    pub previous_tick: Option<(DateTime<Utc>, Duration)>,
}

/// The policy uses the occupancy fields of a game's presence reply.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    pub session_id: String,
    pub observation: String,
    #[serde(default)]
    pub observation_restarted: bool,
    pub reliable: bool,
    pub client_count: u64,
    pub player_count: u64,
    pub idle_seconds: f64,
    pub observed_seconds: f64,
}

impl Inputs {
    pub(crate) fn record_presence(
        &mut self,
        name: &str,
        session: &str,
        master: bool,
        value: Value,
    ) -> Result<()> {
        let day = value["day"].as_u64().filter(|day| *day > 0);
        let presence: Presence = serde_json::from_value(value)?;
        if presence.session_id != session {
            return Ok(());
        }
        self.presence.insert(name.to_owned(), presence);
        if master {
            self.master_day = day;
        }
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        crate::mods::validate_targets(&self.mod_targets)?;
        ensure!(
            !self.all_ready || self.game_running,
            "a stopped room cannot be ready"
        );
        ensure!(
            self.master_day.is_none_or(|day| day > 0),
            "world day must be positive"
        );
        let names: BTreeSet<_> = self.expected_shards.iter().collect();
        ensure!(
            names.len() == self.expected_shards.len() && names.iter().all(|name| !name.is_empty()),
            "expected shards must be nonempty and unique"
        );
        for presence in self.presence.values() {
            presence.validate()?;
        }
        Ok(())
    }

    pub(crate) fn reliable(&self) -> bool {
        self.all_ready
            && !self.expected_shards.is_empty()
            && self.presence.len() == self.expected_shards.len()
            && self.expected_shards.iter().all(|name| {
                self.presence
                    .get(name)
                    .is_some_and(|presence| presence.reliable)
            })
    }

    pub(crate) fn reliable_empty(&self) -> bool {
        self.reliable() && self.presence.values().all(Presence::empty)
    }
}

impl Presence {
    fn empty(&self) -> bool {
        self.client_count == 0 && self.player_count == 0
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            !self.session_id.is_empty() && !self.observation.is_empty(),
            "presence identity is missing"
        );
        ensure!(
            self.idle_seconds >= 0.0
                && self.idle_seconds <= self.observed_seconds
                && Duration::try_from_secs_f64(self.observed_seconds)
                    .ok()
                    .and_then(|duration| TimeDelta::from_std(duration).ok())
                    .is_some(),
            "invalid presence durations"
        );
        Ok(())
    }

    fn last_activity(&self, at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if !self.empty() {
            return Some(at);
        }
        if self.idle_seconds == self.observed_seconds {
            return None;
        }
        let idle =
            TimeDelta::from_std(Duration::try_from_secs_f64(self.idle_seconds).ok()?).ok()?;
        at.checked_sub_signed(idle)
    }
}

/// A normal closure can carry this timestamp across the next opening of the same worlds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClosedActivity {
    pub sessions: BTreeMap<String, String>,
    pub last_active_at: DateTime<Utc>,
}

/// Per-process observation identities and times are only meaningful while the game is running.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IdleClock {
    pub last: Option<ClosedActivity>,
    observations: BTreeMap<String, (String, f64)>,
}

impl IdleClock {
    pub fn reopen(last: Option<ClosedActivity>) -> Self {
        Self {
            last,
            ..Self::default()
        }
    }

    fn continuous(&self, name: &str, presence: &Presence) -> bool {
        self.last.as_ref().and_then(|last| last.sessions.get(name)) == Some(&presence.session_id)
            && self.observations.get(name).map_or(
                !presence.observation_restarted,
                |(identity, seconds)| {
                    identity == &presence.observation && *seconds <= presence.observed_seconds
                },
            )
    }

    fn observe(&mut self, now: DateTime<Utc>, inputs: &Inputs) {
        if !inputs.reliable() {
            // Busy ticks skip sampling. The next observation checks continuity.
            if inputs.game_running
                && !inputs.busy
                && !inputs.clean_stop_in_progress
                && !self.observations.is_empty()
            {
                *self = Self::default();
            }
            return;
        }
        let last_active_at = self
            .last
            .as_ref()
            .filter(|last| {
                last.sessions.len() == inputs.presence.len()
                    && inputs
                        .presence
                        .iter()
                        .all(|(name, p)| self.continuous(name, p))
            })
            .map_or(now, |last| last.last_active_at.min(now));
        self.last = Some(ClosedActivity {
            sessions: inputs
                .presence
                .iter()
                .map(|(name, p)| (name.clone(), p.session_id.clone()))
                .collect(),
            last_active_at: inputs
                .presence
                .values()
                .filter_map(|p| p.last_activity(now))
                .fold(last_active_at, Ord::max),
        });
        self.observations = inputs
            .presence
            .iter()
            .map(|(name, p)| (name.clone(), (p.observation.clone(), p.observed_seconds)))
            .collect();
    }

    fn regeneration_due(
        &mut self,
        now: DateTime<Utc>,
        inputs: &Inputs,
    ) -> Option<(&mut ClosedActivity, u64)> {
        let day = inputs.master_day?;
        let activity = self.last.as_mut()?;
        (inputs.reliable_empty() && now - activity.last_active_at > retention(day))
            .then_some((activity, day))
    }

    pub(crate) fn confirm_regeneration(
        &mut self,
        now: DateTime<Utc>,
        inputs: &Inputs,
        expected_sessions: &BTreeMap<String, String>,
    ) -> Result<bool> {
        inputs.validate()?;
        self.observe(now, inputs);
        let Some((activity, _)) = self.regeneration_due(now, inputs) else {
            return Ok(false);
        };
        Ok(&activity.sessions == expected_sessions)
    }

    pub(crate) fn close(
        &self,
        receipts: &BTreeMap<String, (DateTime<Utc>, Presence)>,
    ) -> Option<ClosedActivity> {
        let Some(mut last) = self.last.clone() else {
            return Some(ClosedActivity {
                sessions: receipts
                    .iter()
                    .map(|(name, (_, p))| (name.clone(), p.session_id.clone()))
                    .collect(),
                last_active_at: receipts.values().map(|(at, _)| *at).max()?,
            });
        };
        if last.sessions.len() != receipts.len() {
            return None;
        }
        let previous_activity = last.last_active_at;
        for (name, (at, presence)) in receipts {
            if !presence.reliable || !self.continuous(name, presence) || *at < previous_activity {
                return None;
            }
            if let Some(active) = presence.last_activity(*at) {
                last.last_active_at = last.last_active_at.max(active);
            }
        }
        Some(last)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClosingNotice {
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
    pub current_opening: Option<DateTime<Utc>>,
    pub last_opening: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_activity: Option<ClosedActivity>,
    #[serde(skip)]
    pub clock: IdleClock,
    // Older Agents stored the last poll here without a final observation from the game.
    #[serde(default, rename = "activity", skip_serializing)]
    legacy_activity: Option<LegacyActivity>,
    pub mods: ModMaintenance,
    last_closing_notice: Option<ClosingNotice>,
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

    pub(crate) fn from_document(document: &serde_json::Map<String, Value>) -> Result<Self> {
        let state = state_section(document, "policy_state")?;
        Self::validate(&state)?;
        Ok(state)
    }

    pub fn save(&self, room: &mut RoomLock) -> Result<()> {
        self.validate()?;
        room.update_state(|control| {
            control.insert("policy_state".into(), serde_json::to_value(self)?);
            Ok(())
        })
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
pub struct ModMaintenance {
    pub phase: ModPhase,
    pub attempts: u8,
    pub manual: bool,
    pub resume_game: bool,
    pub targets: crate::mods::UpdateTargets,
    pub error: Option<String>,
    pub origin: Option<ModOrigin>,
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
            policy_state.insert("mods".into(), serde_json::to_value(mods)?);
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

    fn validate(&self) -> Result<()> {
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

    fn retry(&mut self, now: DateTime<Utc>, error: String) {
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
    let when = if seconds == 0 {
        "即将".to_owned()
    } else if seconds >= 60 {
        format!("将在约 {} 分钟后", (seconds + 59) / 60)
    } else {
        format!("将在{seconds}秒后")
    };
    format!("本房间{when}重启更新 MOD，预计耗时约 5 分钟，请提前安排游戏进度。")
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

pub fn render_countdown(notice: &Countdown, remaining: f64) -> Result<String> {
    notice.validate()?;
    ensure!(
        remaining.is_finite() && remaining >= 0.0,
        "countdown time must be finite and nonnegative"
    );
    let seconds = remaining.ceil();
    let when = if seconds == 0.0 {
        "即将".to_owned()
    } else if seconds >= 60.0 {
        format!("将在约 {} 分钟后", (seconds / 60.0).ceil())
    } else {
        format!("将在{seconds}秒后")
    };
    let mut output = String::new();
    let mut characters = notice.template.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '{' if characters.peek() == Some(&'{') => {
                characters.next();
                output.push('{');
            }
            '}' if characters.peek() == Some(&'}') => {
                characters.next();
                output.push('}');
            }
            '{' => {
                let name: String = characters
                    .by_ref()
                    .take_while(|character| *character != '}')
                    .collect();
                let value = match name.as_str() {
                    "remaining" => seconds.to_string(),
                    "minutes" => (seconds / 60.0).ceil().to_string(),
                    "when" => when.clone(),
                    _ => match &notice.parameters[&name] {
                        Value::String(value) => value.clone(),
                        value => value.to_string(),
                    },
                };
                output.push_str(&value);
            }
            character => output.push(character),
        }
    }
    Ok(output)
}

/// Slow sends never extend the deadline or replay missed notices. Returning false
/// from send stops the countdown; dropping this future performs no extra send.
pub async fn countdown<F, Fut>(notice: &Countdown, mut send: F) -> Result<bool>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<bool>>,
{
    notice.validate()?;
    let delay = Duration::try_from_secs_f64(notice.delay)?;
    let interval = Duration::try_from_secs_f64(notice.interval)?;
    let deadline = Instant::now()
        .checked_add(delay)
        .context("countdown deadline is out of range")?;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !send(render_countdown(notice, remaining.as_secs_f64())?).await? {
            return Ok(false);
        }
        if remaining.is_zero() {
            return Ok(true);
        }
        tokio::time::sleep_until(next_notice(deadline, remaining, interval)).await;
    }
}

pub(crate) fn next_notice(deadline: Instant, remaining: Duration, interval: Duration) -> Instant {
    let offset = remaining.as_nanos().saturating_sub(1) / interval.as_nanos() * interval.as_nanos();
    deadline
        - Duration::new(
            (offset / 1_000_000_000) as u64,
            (offset % 1_000_000_000) as u32,
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_stay_aligned_to_the_monotonic_deadline() {
        let begin = Instant::now();
        let deadline = begin + Duration::from_secs(90);
        assert_eq!(
            next_notice(deadline, Duration::from_secs(90), Duration::from_secs(30)),
            begin + Duration::from_secs(30)
        );
        // A send taking 75 seconds reaches the next loop immediately; its next
        // notice is due at the deadline, not 30 seconds after that slow send.
        assert_eq!(
            next_notice(deadline, Duration::from_secs(15), Duration::from_secs(30)),
            deadline
        );
    }

    #[test]
    fn queued_maintenance_keeps_its_continuation_until_completion() {
        let mut state = PolicyState::default();
        state.queue_mod_update(false).unwrap();
        let origin = state.mods.origin.clone().unwrap();
        assert_eq!(origin.source, ModSource::Manual);
        let mut encoded = serde_json::to_value(&state).unwrap();
        encoded["mods"]["origin"]["source"] = serde_json::json!("unknown_source");
        assert!(serde_json::from_value::<PolicyState>(encoded).is_err());
        let mut invalid = state.clone();
        invalid.mods.origin.as_mut().unwrap().operation_id = "invalid-id".into();
        assert!(invalid.mods.validate().is_err());
        let mut state: PolicyState =
            serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
        state.resume_after_restart(Utc::now()).unwrap();
        assert_eq!(state.mods.origin.as_ref(), Some(&origin));
        assert!(state.mods.manual);
        assert!(!state.mods.resume_game);
        assert_eq!(
            state.mods.action(Utc::now(), &Inputs::default()).unwrap(),
            Some(Action::UpdateMods { attempt: 1 })
        );
        state.finish_mod_update(Utc::now(), Ok(())).unwrap();
        assert_eq!(state.mods.phase, ModPhase::Idle);
        assert!(!state.mods.manual);
        assert!(state.mods.resume_game);
    }
}

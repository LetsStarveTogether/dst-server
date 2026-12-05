//! Shard occupancy inputs and continuous idle-world tracking.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use anyhow::{Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::retention;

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

    pub(super) fn validate(&self) -> Result<()> {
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

    pub(super) fn observe(&mut self, now: DateTime<Utc>, inputs: &Inputs) {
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

    pub(super) fn regeneration_due(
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

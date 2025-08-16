//! Deterministic room policy decisions; the Agent owns execution and persistence.

use anyhow::Result;
use chrono::{DateTime, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};

pub const CHECK_INTERVAL: Duration = Duration::from_secs(30);

pub const MOD_NOTICE_DELAY: Duration = Duration::from_secs(60);

pub const MOD_NOTICE_INTERVAL: Duration = Duration::from_secs(30);

pub const MOD_RETRY_DELAY: Duration = Duration::from_secs(300);

pub const MOD_ATTEMPTS: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyWindow {
    #[serde(with = "minute_time")]
    pub start: NaiveTime,
    #[serde(with = "minute_time")]
    pub end: NaiveTime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub timezone: String,
    pub schedule: Vec<DailyWindow>,
    pub mod_auto_update: bool,
    pub idle_regeneration: bool,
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
    pub fn schedule_at(&self, now: DateTime<Utc>) -> Result<ScheduleState> {
        todo!()
    }

    pub fn plan(
        &self,
        state: &mut PolicyState,
        now: DateTime<Utc>,
        inputs: &Inputs,
    ) -> Result<Plan> {
        todo!()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub game_running: bool,
    pub all_ready: bool,
    pub clean_stop_in_progress: bool,
    pub busy: bool,
    pub writes_in_progress: bool,
    pub faulted: bool,
    pub mods_outdated: bool,
    pub expected_shards: Vec<String>,
    pub presence: BTreeMap<String, Presence>,
    pub master_day: Option<u64>,
    /// Agent uptime from a monotonic clock; supply it to detect wall-clock jumps.
    pub monotonic: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presence {
    pub session_id: String,
    pub observation: String,
    pub reliable: bool,
    pub client_count: u64,
    pub player_count: u64,
    pub idle_seconds: f64,
    pub observed_seconds: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Activity {
    pub sessions: BTreeMap<String, String>,
    pub observations: BTreeMap<String, String>,
    pub observed_seconds: BTreeMap<String, f64>,
    pub last_active_at: DateTime<Utc>,
    pub clean_shutdown: bool,
    pub interrupted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClosingNotice {
    close: DateTime<Utc>,
    minutes: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyState {
    pub version: u8,
    pub current_opening: Option<DateTime<Utc>>,
    pub last_opening: Option<DateTime<Utc>>,
    pub activity: Option<Activity>,
    pub mods: ModMaintenance,
    last_closing_notice: Option<ClosingNotice>,
    // Each Agent tick reloads this state; initialization resets clocks after a restart.
    last_wall: Option<DateTime<Utc>>,
    last_monotonic: Option<Duration>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModMaintenance {
    pub phase: ModPhase,
    pub attempts: u8,
    pub manual: bool,
    pub observed_outdated: bool,
    pub error: Option<String>,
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
    Retry {
        not_before: DateTime<Utc>,
    },
    Failed,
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
        message: String,
    },
    UpdateMods {
        attempt: u8,
    },
    Regenerate {
        expected_sessions: BTreeMap<String, String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Schedule,
    ModUpdate,
    ModFailure,
}

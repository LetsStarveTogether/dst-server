//! Daily schedule windows, timezone resolution, and merged opening intervals.

use anyhow::{Context, Result, bail, ensure};
use chrono::{
    DateTime, Days, LocalResult, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Timelike, Utc,
};
use serde::{Deserialize, Serialize};

crate::validation::object! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct DailyWindow {
        #[serde(with = "minute_time")]
        pub start: NaiveTime,
        #[serde(with = "minute_time")]
        pub end: NaiveTime,
    }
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
#[serde(deny_unknown_fields)]
pub struct ScheduleState {
    pub open: bool,
    /// The UTC start of the merged opening; None means continuously open.
    pub opening_id: Option<DateTime<Utc>>,
    pub next_change: Option<DateTime<Utc>>,
}

pub(super) fn schedule_in(
    schedule: &[DailyWindow],
    now: DateTime<Utc>,
    zone: impl TimeZone,
) -> Result<ScheduleState> {
    let windows = merged_minutes(schedule);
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
            intervals.push((start, end));
        }
    }
    for (start, end) in merge_intervals(intervals) {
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

fn merge_intervals<T: Ord + Copy>(mut intervals: Vec<(T, T)>) -> Vec<(T, T)> {
    intervals.sort_unstable();
    let mut merged: Vec<(T, T)> = Vec::new();
    for (start, end) in intervals {
        if start >= end {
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
    merged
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
    let mut merged = merge_intervals(ranges);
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

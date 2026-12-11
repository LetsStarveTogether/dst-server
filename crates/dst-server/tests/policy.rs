use std::{collections::BTreeMap, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use dst_server::{
    runtime::files::RoomLock,
    runtime::model::{Countdown, CountdownParameter},
    runtime::mods::{UpdateTarget, UpdateTargets},
    runtime::policy::{
        Action, Inputs, ModPhase, Policy, PolicyState, Presence, StopReason, countdown,
        render_countdown, retention,
    },
};
use serde_json::json;

fn at(value: &str) -> DateTime<Utc> {
    value.parse().unwrap()
}

fn make_policy(timezone: &str, windows: &[(&str, &str)]) -> Policy {
    serde_json::from_value(json!({
        "timezone": timezone,
        "schedule": windows.iter().map(|(start, end)| json!({"start": start, "end": end})).collect::<Vec<_>>()
    })).unwrap()
}

fn running() -> Inputs {
    Inputs {
        game_running: true,
        all_ready: true,
        expected_shards: vec!["Master".into(), "Caves".into()],
        presence: ["Master", "Caves"]
            .into_iter()
            .map(|name| {
                (
                    name.into(),
                    Presence {
                        session_id: format!("{name}-world"),
                        observation: format!("{name}-observation"),
                        observation_restarted: false,
                        reliable: true,
                        client_count: 0,
                        player_count: 0,
                        idle_seconds: 0.0,
                        observed_seconds: 0.0,
                    },
                )
            })
            .collect(),
        master_day: Some(1),
        ..Inputs::default()
    }
}

fn mod_targets(version: &str) -> UpdateTargets {
    [(
        2189004162,
        UpdateTarget {
            version: version.into(),
            shards: ["Master".into(), "Caves".into()].into(),
        },
    )]
    .into()
}

fn elapsed(input: &mut Inputs, seconds: f64) {
    for presence in input.presence.values_mut() {
        presence.idle_seconds = seconds;
        presence.observed_seconds = seconds;
    }
}

#[test]
fn default_schedule_follows_system_timezone() {
    const CHILD: &str = "DST_TEST_SYSTEM_TIMEZONE";
    let cases = [
        ("UTC", "2026-10-01T09:00:00Z"),
        ("Asia/Tokyo", "2026-10-01T00:00:00Z"),
    ];
    if let Ok(zone) = std::env::var(CHILD) {
        let start = at(cases.iter().find(|(name, _)| *name == zone).unwrap().1);
        let policy: Policy = serde_json::from_value(json!({
            "schedule": [{"start": "09:00", "end": "11:00"}]
        }))
        .unwrap();
        assert!(
            !policy
                .schedule_at(start - TimeDelta::seconds(1))
                .unwrap()
                .open
        );
        let current = policy.schedule_at(start).unwrap();
        assert!(current.open);
        assert_eq!(current.opening_id, Some(start));
        assert_eq!(current.next_change, Some(start + TimeDelta::hours(2)));
        let explicit = make_policy("America/New_York", &[("09:00", "11:00")]);
        assert_eq!(
            explicit
                .schedule_at(at("2026-10-01T13:00:00Z"))
                .unwrap()
                .opening_id,
            Some(at("2026-10-01T13:00:00Z"))
        );
        let notice = policy
            .plan(
                &mut PolicyState::default(),
                start + TimeDelta::minutes(119),
                &running(),
            )
            .unwrap();
        assert!(
            matches!(notice.action, Some(Action::Announce { message, .. }) if message.contains("09:00"))
        );
        return;
    }
    // Each process gets its own timezone; parallel tests keep their environment.
    for (zone, _) in cases {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "default_schedule_follows_system_timezone",
                "--nocapture",
            ])
            .env(CHILD, zone)
            .env("TZ", zone)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{zone}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn schedules_merge_across_midnight_and_include_start_only() {
    let policy = make_policy("Asia/Shanghai", &[("22:00", "02:00"), ("01:00", "03:00")]);
    let before = policy.schedule_at(at("2026-10-01T13:59:59Z")).unwrap();
    assert!(!before.open);
    assert_eq!(before.next_change, Some(at("2026-10-01T14:00:00Z")));
    for now in ["2026-10-01T14:00:00Z", "2026-10-01T18:30:00Z"] {
        let current = policy.schedule_at(at(now)).unwrap();
        assert!(current.open);
        assert_eq!(current.opening_id, Some(at("2026-10-01T14:00:00Z")));
        assert_eq!(current.next_change, Some(at("2026-10-01T19:00:00Z")));
    }
    let closed = policy.schedule_at(at("2026-10-01T19:00:00Z")).unwrap();
    assert!(!closed.open);
    assert_eq!(closed.next_change, Some(at("2026-10-02T14:00:00Z")));
    let always = make_policy("UTC", &[("00:00", "12:00"), ("12:00", "00:00")]);
    assert_eq!(
        always
            .schedule_at(at("2026-10-01T12:00:00Z"))
            .unwrap()
            .next_change,
        None
    );
}

#[test]
fn schedule_dst_has_one_opening_and_skipped_times_advance() {
    let fall = make_policy("America/New_York", &[("01:15", "01:45")]);
    for now in ["2026-11-01T05:30:00Z", "2026-11-01T06:30:00Z"] {
        let current = fall.schedule_at(at(now)).unwrap();
        assert!(current.open);
        assert_eq!(current.opening_id, Some(at("2026-11-01T05:15:00Z")));
        assert_eq!(current.next_change, Some(at("2026-11-01T06:45:00Z")));
    }
    let spring = make_policy("America/New_York", &[("02:15", "04:00")]);
    let current = spring.schedule_at(at("2026-03-08T07:00:00Z")).unwrap();
    assert_eq!(current.opening_id, Some(at("2026-03-08T07:00:00Z")));
    assert_eq!(current.next_change, Some(at("2026-03-08T08:00:00Z")));
    let skipped_date = make_policy("Pacific/Apia", &[("12:00", "13:00")]);
    let current = skipped_date
        .schedule_at(at("2011-12-30T09:00:00Z"))
        .unwrap();
    assert!(!current.open);
    assert_eq!(current.next_change, Some(at("2011-12-30T22:00:00Z")));
}

#[test]
fn scheduled_announcements_are_deduplicated_until_restart_without_writing_state() {
    let directory = tempfile::tempdir().unwrap();
    let mut room = RoomLock::try_acquire(directory.path()).unwrap();
    let policy = make_policy("UTC", &[("10:00", "12:00")]);
    let now = at("2026-10-02T11:57:05Z");
    let mut state = PolicyState::default();
    for _ in 0..2 {
        let first = policy.plan(&mut state, now, &running()).unwrap();
        assert!(first.new_opening.is_some());
        assert!(matches!(first.action, Some(Action::Announce { .. })));
        let next = policy
            .plan(&mut state, now + TimeDelta::seconds(30), &running())
            .unwrap();
        assert_eq!(next.new_opening, None);
        assert_eq!(next.action, None);
        state.save(&mut room).unwrap();
        assert!(room.read_state().unwrap().is_empty());
        state = PolicyState::load(&room).unwrap();
    }
}

#[test]
fn openings_are_deduplicated_within_an_agent_across_clock_changes() {
    let policy = make_policy("UTC", &[("10:00", "12:00")]);
    let mut state = PolicyState::default();
    let mut input = running();
    let first = at("2026-10-02T10:30:00Z");
    assert_eq!(
        policy.plan(&mut state, first, &input).unwrap().new_opening,
        Some(at("2026-10-02T10:00:00Z"))
    );
    assert_eq!(
        policy.plan(&mut state, first, &input).unwrap().new_opening,
        None
    );
    let step = Duration::from_secs(30);
    input.previous_tick = Some((first, step));
    assert_eq!(
        policy
            .plan(&mut state, first - TimeDelta::days(1), &input)
            .unwrap()
            .new_opening,
        None
    );
    input.previous_tick = Some((first - TimeDelta::days(1), step));
    assert_eq!(
        policy.plan(&mut state, first, &input).unwrap().new_opening,
        None
    );
    input.previous_tick = Some((first, step));
    assert_eq!(
        policy
            .plan(&mut state, first + TimeDelta::days(1), &input)
            .unwrap()
            .new_opening,
        None
    );
    input.previous_tick = Some((first + TimeDelta::days(1), step));
    assert_eq!(
        policy
            .plan(
                &mut state,
                first + TimeDelta::days(1) + TimeDelta::seconds(30),
                &input
            )
            .unwrap()
            .new_opening,
        None
    );
    // A subsequent ordinary opening should still be observed.
    input.previous_tick = Some((
        first + TimeDelta::days(1) + TimeDelta::seconds(30),
        Duration::from_secs(86400 - 30),
    ));
    assert!(
        policy
            .plan(&mut state, first + TimeDelta::days(2), &input)
            .unwrap()
            .new_opening
            .is_some()
    );
}

#[test]
fn mod_countdown_stops_then_retries_three_total_attempts() {
    let policy = Policy::default();
    let mut state = PolicyState::default();
    let now = at("2026-10-02T10:00:00Z");
    let mut input = running();
    input.mod_targets = mod_targets("2");
    assert!(matches!(
        policy.plan(&mut state, now, &input).unwrap().action,
        Some(Action::Announce { .. })
    ));
    assert!(
        policy
            .plan(&mut state, now + TimeDelta::seconds(29), &input)
            .unwrap()
            .action
            .is_none()
    );
    assert!(matches!(
        policy
            .plan(&mut state, now + TimeDelta::seconds(30), &input)
            .unwrap()
            .action,
        Some(Action::Announce { .. })
    ));
    assert!(matches!(
        policy
            .plan(&mut state, now + TimeDelta::seconds(60), &input)
            .unwrap()
            .action,
        Some(Action::Stop {
            reason: StopReason::ModUpdate,
            message: Some(_)
        })
    ));
    input = Inputs::default();
    let mut update_at = now + TimeDelta::seconds(61);
    for attempt in 1..=3 {
        assert_eq!(
            policy.plan(&mut state, update_at, &input).unwrap().action,
            Some(Action::UpdateMods { attempt })
        );
        assert!(
            policy
                .plan(&mut state, update_at, &input)
                .unwrap()
                .action
                .is_none()
        );
        state
            .finish_mod_update(update_at, Err("download failed".into()))
            .unwrap();
        assert!(
            policy
                .plan(&mut state, update_at + TimeDelta::seconds(299), &input)
                .unwrap()
                .action
                .is_none()
        );
        update_at += TimeDelta::seconds(300);
    }
    let failure = policy.plan(&mut state, update_at, &input).unwrap();
    assert!(failure.fault.is_some());
    assert!(failure.action.is_none());
    state.queue_mod_update(true).unwrap();
    assert_eq!(
        policy.plan(&mut state, update_at, &input).unwrap().action,
        Some(Action::UpdateMods { attempt: 1 })
    );
}

#[test]
fn late_countdown_tick_remains_valid_until_its_deadline() {
    let policy = Policy::default();
    let mut state = PolicyState::default();
    let now = at("2026-10-02T10:00:00Z");
    let mut input = Inputs {
        mod_targets: mod_targets("2"),
        ..running()
    };
    policy.plan(&mut state, now, &input).unwrap();
    let reminder = now + TimeDelta::hours(1) + TimeDelta::microseconds(59_999_500);
    input.previous_tick = Some((now, Duration::from_micros(59_999_500)));
    let plan = policy.plan(&mut state, reminder, &input).unwrap();
    assert!(
        matches!(plan.action, Some(Action::Announce { ref message, .. }) if message.contains("1秒"))
    );
    input.previous_tick = Some((reminder, Duration::from_micros(500)));
    assert!(matches!(
        policy
            .plan(&mut state, reminder + TimeDelta::microseconds(500), &input)
            .unwrap()
            .action,
        Some(Action::Stop {
            reason: StopReason::ModUpdate,
            ..
        })
    ));
}

#[test]
fn closing_preempts_mod_notice_and_started_writes_finish_closed() {
    let policy = make_policy("UTC", &[("10:00", "12:00")]);
    let mut state = PolicyState::default();
    let mut input = running();
    input.mod_targets = mod_targets("2");
    let now = at("2026-10-02T11:59:30Z");
    let warning = policy.plan(&mut state, now, &input).unwrap();
    assert!(
        matches!(warning.action, Some(Action::Announce { ref message, .. }) if message.contains("定时关闭"))
    );
    assert_eq!(state.mods.phase, ModPhase::Pending);
    assert!(matches!(
        policy
            .plan(&mut state, now + TimeDelta::seconds(30), &input)
            .unwrap()
            .action,
        Some(Action::Stop {
            reason: StopReason::Schedule,
            ..
        })
    ));
    input = Inputs::default();
    assert!(
        policy
            .plan(&mut state, now + TimeDelta::minutes(1), &input)
            .unwrap()
            .action
            .is_none()
    );
    let next = at("2026-10-03T10:00:00Z");
    assert_eq!(
        policy.plan(&mut state, next, &input).unwrap().action,
        Some(Action::UpdateMods { attempt: 1 })
    );
    input.writes_in_progress = true;
    assert!(
        policy
            .plan(&mut state, at("2026-10-03T12:00:00Z"), &input)
            .unwrap()
            .action
            .is_none()
    );
    state
        .finish_mod_update(at("2026-10-03T12:01:00Z"), Ok(()))
        .unwrap();
    input.writes_in_progress = false;
    assert!(
        policy
            .plan(&mut state, at("2026-10-03T12:01:00Z"), &input)
            .unwrap()
            .action
            .is_none()
    );
    assert_eq!(
        policy
            .plan(&mut state, at("2026-10-04T10:00:00Z"), &input)
            .unwrap()
            .action,
        Some(Action::Start)
    );
    assert_eq!(state.mods.phase, ModPhase::Verifying);
    assert_eq!(state.mods.attempts, 1);
}

#[test]
fn manual_mod_maintenance_runs_while_closed_and_recovery_is_exhausted() {
    let policy = make_policy("UTC", &[("18:00", "00:00")]);
    let mut state = PolicyState::default();
    let input = Inputs {
        faulted: true,
        ..Inputs::default()
    };
    let now = at("2026-10-02T10:00:00Z");
    state.queue_mod_update(true).unwrap();
    let plan = policy.plan(&mut state, now, &input).unwrap();
    assert!(!plan.schedule.open);
    assert_eq!(plan.action, Some(Action::UpdateMods { attempt: 1 }));
    state.finish_mod_update(now, Ok(())).unwrap();
    assert!(
        policy
            .plan(&mut state, now, &input)
            .unwrap()
            .action
            .is_none()
    );
}

#[test]
fn manual_download_keeps_recovery_closed_until_a_valid_start_reset() {
    let policy = Policy::default();
    let now = at("2026-10-02T10:00:00Z");
    let mut state = PolicyState::default();
    state.mods.targets = mod_targets("2");
    state.queue_mod_update(true).unwrap();
    let mut input = Inputs {
        faulted: true,
        ..Default::default()
    };
    assert_eq!(
        policy.plan(&mut state, now, &input).unwrap().action,
        Some(Action::UpdateMods { attempt: 1 })
    );
    state.finish_mod_update(now, Ok(())).unwrap();
    let maintenance = state.mods.clone();
    for _ in 0..3 {
        assert!(
            policy
                .plan(&mut state, now, &input)
                .unwrap()
                .action
                .is_none()
        );
        assert_eq!(state.mods, maintenance);
    }
    input.faulted = false;
    assert_eq!(
        policy.plan(&mut state, now, &input).unwrap().action,
        Some(Action::Start)
    );
}

#[test]
fn successful_downloads_require_verification_and_keep_one_budget_across_openings() {
    let policy = make_policy("UTC", &[("10:00", "12:00")]);
    let mut state = PolicyState::default();
    let directory = tempfile::tempdir().unwrap();
    let mut room = RoomLock::try_acquire(directory.path()).unwrap();
    let base = at("2026-10-02T10:00:00Z");
    for attempt in 1..=3 {
        let now = base + TimeDelta::days(i64::from(attempt - 1));
        let input = Inputs {
            mod_targets: mod_targets("2"),
            ..Inputs::default()
        };
        assert_eq!(
            policy.plan(&mut state, now, &input).unwrap().action,
            Some(Action::UpdateMods { attempt })
        );
        state.finish_mod_update(now, Ok(())).unwrap();
        assert_eq!(state.mods.phase, ModPhase::Verifying);
        assert_eq!(state.mods.attempts, attempt);
        assert_eq!(
            policy
                .plan(&mut state, now, &Inputs::default())
                .unwrap()
                .action,
            Some(Action::Start)
        );
        state.save(&mut room).unwrap();
        state = PolicyState::load(&room).unwrap();
        state.resume_after_restart(now).unwrap();
        for error in ["Steam unavailable", "RPC missing expected shard"] {
            state.verify_mod_update(now, Err(error.into())).unwrap();
            assert!(
                policy
                    .plan(&mut state, now, &running())
                    .unwrap()
                    .action
                    .is_none()
            );
            assert_eq!(state.mods.phase, ModPhase::Verifying);
            assert_eq!(state.mods.attempts, attempt);
        }
        // A new remote publication belongs to the unfinished event, with the same budget.
        state
            .verify_mod_update(now, Ok(mod_targets(&format!("target-{attempt}"))))
            .unwrap();
        assert_eq!(state.mods.attempts, attempt);
        let closed = now + TimeDelta::hours(2);
        assert!(
            policy
                .plan(&mut state, closed, &Inputs::default())
                .unwrap()
                .action
                .is_none()
        );
        state.save(&mut room).unwrap();
        state = PolicyState::load(&room).unwrap();
        state.resume_after_restart(closed).unwrap();
    }
    for day in 3..=5 {
        let next = policy
            .plan(&mut state, base + TimeDelta::days(day), &Inputs::default())
            .unwrap();
        assert!(next.fault.is_some());
        assert!(next.action.is_none());
        assert_eq!(state.mods.phase, ModPhase::Failed);
        assert_eq!(state.mods.attempts, 3);
    }
    let targets = state.mods.targets.clone();
    state.queue_mod_update(false).unwrap();
    assert_eq!(state.mods.targets, targets);
    assert_eq!(state.mods.attempts, 0);
    assert_eq!(
        policy
            .plan(&mut state, base + TimeDelta::days(6), &Inputs::default())
            .unwrap()
            .action,
        Some(Action::UpdateMods { attempt: 1 })
    );
}

#[test]
fn verified_updates_release_the_budget_and_manual_downloads_preserve_target_semantics() {
    for has_target in [false, true] {
        for restart in [false, true] {
            let policy = Policy::default();
            let mut state = PolicyState::default();
            let now = at("2026-10-02T10:00:00Z");
            if has_target {
                state.mods.targets = mod_targets("2");
            }
            state.queue_mod_update(restart).unwrap();
            assert_eq!(state.mods.resume_game, restart);
            assert_eq!(
                policy
                    .plan(&mut state, now, &Inputs::default())
                    .unwrap()
                    .action,
                Some(Action::UpdateMods { attempt: 1 })
            );
            state.finish_mod_update(now, Ok(())).unwrap();
            if has_target {
                assert_eq!(state.mods.phase, ModPhase::Verifying);
                assert_eq!(state.mods.attempts, 1);
                state
                    .verify_mod_update(now, Ok(UpdateTargets::new()))
                    .unwrap();
            }
            assert_eq!(state.mods, Default::default());
            let input = Inputs {
                mod_targets: mod_targets("3"),
                ..Inputs::default()
            };
            assert_eq!(
                policy.plan(&mut state, now, &input).unwrap().action,
                Some(Action::UpdateMods { attempt: 1 })
            );
            assert_eq!(state.mods.targets, mod_targets("3"));
        }
    }
}

#[test]
fn disabling_automatic_updates_waits_for_download_writes_and_preserves_manual_work() {
    let policy = Policy {
        mod_auto_update: false,
        ..Default::default()
    };
    let now = at("2026-10-02T10:00:00Z");
    for manual in [false, true] {
        let mut state = PolicyState::default();
        if manual {
            state.mods.targets = mod_targets("2");
            state.queue_mod_update(true).unwrap();
        }
        Policy::default()
            .plan(
                &mut state,
                now,
                &Inputs {
                    mod_targets: mod_targets("2"),
                    ..Default::default()
                },
            )
            .unwrap();
        policy
            .plan(
                &mut state,
                now,
                &Inputs {
                    writes_in_progress: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(state.mods.phase, ModPhase::Updating);
        state.finish_mod_update(now, Ok(())).unwrap();
        policy.plan(&mut state, now, &Inputs::default()).unwrap();
        assert_eq!(
            state.mods.phase,
            if manual {
                ModPhase::Verifying
            } else {
                ModPhase::Idle
            }
        );
    }
}

#[test]
fn a_missing_runtime_section_initializes_but_an_active_task_needs_its_origin() {
    let directory = tempfile::tempdir().unwrap();
    let mut room = RoomLock::try_acquire(directory.path()).unwrap();
    Policy::default().save(&mut room).unwrap();
    let mut state = PolicyState::load(&room).unwrap();
    assert_eq!(state, PolicyState::default());
    state.queue_mod_update(true).unwrap();
    state.save(&mut room).unwrap();
    room.update_state(|document| {
        document.get_mut("policy_state").unwrap()["mods"]
            .as_object_mut()
            .unwrap()
            .remove("origin");
        Ok(())
    })
    .unwrap();
    let before = room.read_state().unwrap();
    let error = PolicyState::load(&room).unwrap_err();
    assert!(error.to_string().contains("policy_state.mods.origin"));
    assert_eq!(room.read_state().unwrap(), before);
}

#[test]
fn idle_requires_continuous_observation_and_strict_threshold() {
    for (day, hours) in [
        (8, 6),
        (9, 24),
        (30, 24),
        (31, 36),
        (70, 36),
        (71, 72),
        (280, 72),
        (281, 168),
    ] {
        assert_eq!(retention(day), TimeDelta::hours(hours));
    }
    let policy = Policy {
        idle_regeneration: true,
        ..Policy::default()
    };
    let mut state = PolicyState::default();
    let mut input = running();
    let now = at("2026-10-02T10:00:00Z");
    policy.plan(&mut state, now, &input).unwrap();
    elapsed(&mut input, 21600.0);
    assert!(
        policy
            .plan(&mut state, now + TimeDelta::hours(6), &input)
            .unwrap()
            .action
            .is_none()
    );
    elapsed(&mut input, 21601.0);
    assert!(matches!(
        policy
            .plan(&mut state, now + TimeDelta::seconds(21601), &input)
            .unwrap()
            .action,
        Some(Action::Regenerate { .. })
    ));
    input.presence.get_mut("Caves").unwrap().client_count = 1;
    policy
        .plan(&mut state, now + TimeDelta::seconds(21602), &input)
        .unwrap();
    input.presence.get_mut("Caves").unwrap().client_count = 0;
    input.presence.get_mut("Caves").unwrap().reliable = false;
    policy
        .plan(&mut state, now + TimeDelta::hours(7), &input)
        .unwrap();
    input.presence.get_mut("Caves").unwrap().reliable = true;
    elapsed(&mut input, 86400.0);
    assert!(
        policy
            .plan(&mut state, now + TimeDelta::days(1), &input)
            .unwrap()
            .action
            .is_none()
    );
    assert_eq!(
        state.clock.last.as_ref().unwrap().last_active_at,
        now + TimeDelta::days(1)
    );
    let disabled_at = now + TimeDelta::days(2);
    Policy::default()
        .plan(&mut state, disabled_at, &input)
        .unwrap();
    assert!(state.clock.last.is_none());
    let enabled_at = disabled_at + TimeDelta::days(3);
    assert!(
        policy
            .plan(&mut state, enabled_at, &input)
            .unwrap()
            .action
            .is_none()
    );
    assert_eq!(state.clock.last.unwrap().last_active_at, enabled_at);
}

#[test]
fn clean_shutdown_preserves_idle_but_world_changes_and_clock_jumps_reset_it() {
    let policy = Policy {
        idle_regeneration: true,
        ..Policy::default()
    };
    let now = at("2026-10-02T10:00:00Z");
    let mut state = PolicyState::default();
    let mut input = running();
    policy.plan(&mut state, now, &input).unwrap();
    let stopping = Inputs {
        clean_stop_in_progress: true,
        ..Inputs::default()
    };
    policy
        .plan(&mut state, now + TimeDelta::hours(1), &stopping)
        .unwrap();
    state.closed_activity = state.clock.last.take();
    state = serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
    state
        .resume_after_restart(now + TimeDelta::hours(2))
        .unwrap();
    state.clock = dst_server::runtime::policy::IdleClock::reopen(state.closed_activity.take());
    for presence in input.presence.values_mut() {
        presence.observation.push_str("-new");
    }
    assert!(matches!(
        policy
            .plan(&mut state, now + TimeDelta::hours(7), &input)
            .unwrap()
            .action,
        Some(Action::Regenerate { .. })
    ));
    input.presence.get_mut("Caves").unwrap().session_id = "different-world".into();
    assert!(
        policy
            .plan(&mut state, now + TimeDelta::days(1), &input)
            .unwrap()
            .action
            .is_none()
    );
    state = serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
    input.previous_tick = Some((now + TimeDelta::days(1), Duration::from_secs(30)));
    assert!(
        policy
            .plan(&mut state, now + TimeDelta::days(2), &input)
            .unwrap()
            .action
            .is_none()
    );
    assert_eq!(
        state.clock.last.as_ref().unwrap().last_active_at,
        now + TimeDelta::days(2)
    );
    input.previous_tick = Some((now + TimeDelta::days(2), Duration::from_secs(30)));
    policy
        .plan(
            &mut state,
            now + TimeDelta::days(2) + TimeDelta::seconds(29),
            &input,
        )
        .unwrap();
    assert_eq!(
        state.clock.last.as_ref().unwrap().last_active_at,
        now + TimeDelta::days(2)
    );
}

#[test]
fn saving_policy_preserves_recovery_and_other_control_keys() {
    let directory = tempfile::tempdir().unwrap();
    let mut room = RoomLock::try_acquire(directory.path()).unwrap();
    room.update_state(|control| {
        control.insert(
            "recovery".into(),
            json!({"phase":"used","shards":["Master"]}),
        );
        control.insert("future".into(), json!([1, 2, 3]));
        Ok(())
    })
    .unwrap();
    let expected = make_policy("Asia/Shanghai", &[("09:00", "23:00")]);
    expected.save(&mut room).unwrap();
    PolicyState::default().save(&mut room).unwrap();
    assert_eq!(Policy::load(&room).unwrap(), expected);
    assert_eq!(PolicyState::load(&room).unwrap(), PolicyState::default());
    let control = room.read_state().unwrap();
    assert_eq!(
        control["recovery"],
        json!({"phase":"used","shards":["Master"]})
    );
    assert_eq!(control["future"], json!([1, 2, 3]));
}

#[tokio::test]
async fn zero_notice_and_cancellation_send_no_extra_messages() {
    let notice = Countdown {
        template: "{{{房间_2}}} {when} {remaining} {minutes} {why}".into(),
        delay: 0.0,
        interval: 30.0,
        parameters: BTreeMap::from([
            ("房间_2".into(), CountdownParameter::Number(42.into())),
            ("why".into(), CountdownParameter::Text("更新".into())),
        ]),
    };
    assert_eq!(
        render_countdown(&notice, 60.1).unwrap(),
        "{42} 将在约 2 分钟后 61 2 更新"
    );
    for invalid in [-0.1, f64::NAN, f64::INFINITY] {
        assert!(render_countdown(&notice, invalid).is_err());
    }
    let mut sent = Vec::new();
    assert!(
        countdown(&notice, |message| {
            sent.push(message);
            async { Ok(true) }
        })
        .await
        .unwrap()
    );
    assert_eq!(sent, ["{42} 即将 0 0 更新"]);
    let notice = Countdown {
        delay: 60.0,
        ..notice
    };
    sent.clear();
    assert!(
        !countdown(&notice, |message| {
            sent.push(message);
            async { Ok(false) }
        })
        .await
        .unwrap()
    );
    assert_eq!(sent.len(), 1);
}

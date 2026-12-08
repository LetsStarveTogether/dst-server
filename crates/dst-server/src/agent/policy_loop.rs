use super::*;
use crate::policy::{Action, AnnouncementPurpose, Inputs, ModSource, StopReason};

enum HealthCheck {
    Healthy,
    Unhealthy,
    StopTick,
}

impl Controller {
    fn base_inputs(&self, status: &model::RoomStatus, busy: bool) -> Inputs {
        Inputs {
            game_running: status
                .shards
                .iter()
                .any(|shard| shard.readiness.process_running),
            all_ready: status.phase == Phase::Running
                && status.shards.iter().all(|shard| shard.readiness.ready()),
            busy,
            writes_in_progress: status.operations.current.as_ref().is_some_and(|operation| {
                matches!(operation.method.as_str(), "update_mods" | "configure")
            }),
            clean_stop_in_progress: status.phase == Phase::Stopping
                && !self.room.requires_container_restart(),
            faulted: self.room.requires_container_restart(),
            expected_shards: status
                .shards
                .iter()
                .map(|shard| shard.name.clone())
                .collect(),
            ..Default::default()
        }
    }

    pub(super) async fn inputs(&self, status: &model::RoomStatus) -> Inputs {
        let mut inputs = self.base_inputs(status, false);
        if inputs.all_ready {
            inputs.mod_targets = self.mod_check.lock().unwrap().targets.clone();
            let _ = self.room.sample_presence(status, &mut inputs).await;
            for shard in &status.shards {
                self.room
                    .observe_presence(shard, inputs.presence.get(&shard.name));
            }
        }
        inputs
    }

    pub(super) fn health_generations(&self) -> ShardGenerations {
        self.room
            .driver_states()
            .into_iter()
            .map(|(name, state)| (name, (state.process_id, state.generation)))
            .collect()
    }

    async fn check_health(self: &Arc<Self>) -> model::Result<HealthCheck> {
        if self.room.status().phase != Phase::Running {
            *self.unhealthy.lock().unwrap() = None;
            return Ok(HealthCheck::Unhealthy);
        }
        let generation = self.health_generations();
        let result = self.room.refresh_health().await;
        if generation != self.health_generations() || self.room.status().phase != Phase::Running {
            *self.unhealthy.lock().unwrap() = None;
            *self.stable.lock().unwrap() = None;
            return Ok(HealthCheck::StopTick);
        }
        let healthy = result.is_ok();
        let (expired, changed) = {
            let mut unhealthy = self.unhealthy.lock().unwrap();
            if healthy {
                (false, unhealthy.take().is_some())
            } else {
                let changed = unhealthy
                    .as_ref()
                    .is_none_or(|(previous, _)| *previous != generation);
                if changed {
                    *unhealthy = Some((generation.clone(), Instant::now()));
                }
                (
                    unhealthy.as_ref().unwrap().1.elapsed() >= Duration::from_secs(300),
                    changed,
                )
            }
        };
        if changed {
            self.room.record_management(
                "dst.policy.decision",
                json!({
                    "reason": "control_health",
                    "healthy": healthy,
                    "error": result.as_ref().err(),
                }),
                if healthy { "INFO" } else { "WARN" },
                None,
            );
        }
        if let Err(error) = result
            && expired
        {
            let controller = self.clone();
            tokio::spawn(async move {
                if generation != controller.health_generations()
                    || controller.room.status().phase != Phase::Running
                {
                    return Ok(());
                }
                let mut context = OperationContext::new(Source::Health, Layer::Policy, None);
                let operation = context.status("fault_cleanup", Target::Room);
                let observation =
                    controller
                        .room
                        .begin_operation(&operation, &mut context, "accepted");
                controller.room.record_management(
                    "dst.policy.decision",
                    json!({
                        "reason": "control_unhealthy",
                        "duration_seconds": 300,
                        "error": error,
                    }),
                    "ERROR",
                    Some(&context),
                );
                let result = controller
                    .room
                    .force_fault_in_context(error, Some(&context))
                    .await;
                controller.room.finish_operation(
                    &operation,
                    &context,
                    observation,
                    result.as_ref().map(|_| "completed"),
                );
                result.map(|_| ())
            })
            .await
            .map_err(|_| Error::new(ErrorCode::Internal, "health cleanup worker stopped"))??;
            return Ok(HealthCheck::StopTick);
        }
        Ok(if healthy {
            HealthCheck::Healthy
        } else {
            HealthCheck::Unhealthy
        })
    }

    pub(super) async fn tick(self: &Arc<Self>) -> model::Result<()> {
        if self.closing.load(Ordering::Acquire) || self.room.requires_container_restart() {
            return Ok(());
        }
        let healthy = match self.check_health().await? {
            HealthCheck::Healthy => true,
            HealthCheck::Unhealthy => false,
            HealthCheck::StopTick => return Ok(()),
        };
        let mut interrupted = self.interrupted.subscribe();
        let revision = *interrupted.borrow();
        let history = self.operations.lock().unwrap().clone();
        let before = self.room.status();
        // Native queries can take seconds. Acquire mutation ownership only once
        // they finish, then discard observations crossed by another operation.
        let busy = history.current.is_some()
            || before.operations.current.is_some()
            || self.mutation.available_permits() == 0;
        let observed = if healthy && !busy {
            self.inputs(&before).await
        } else {
            self.base_inputs(&before, busy)
        };
        let permit = self.mutation.clone().try_acquire_owned().ok();
        let current = self.room.status();
        let mut inputs = if permit.is_some()
            && history.current.is_none()
            && before.operations.current.is_none()
            && history == *self.operations.lock().unwrap()
            && before == current
            && revision == *interrupted.borrow()
        {
            observed
        } else {
            self.base_inputs(&current, true)
        };
        inputs.all_ready &= healthy;
        if inputs.all_ready {
            let stable = self.observe_ready(&current);
            if stable >= recovery::STABLE_RESET {
                self.room
                    .with_lock(|lock| recovery::reset_after_stable(lock, stable))?;
            }
        } else {
            *self.stable.lock().unwrap() = None;
        }
        let (plan, before_mods, after_mods, schedule_changed) = self.room.with_lock(|lock| {
            let wall = Utc::now();
            let monotonic = Instant::now();
            let mut previous = self.last_tick.lock().unwrap();
            let mut clock = self.idle_clock.lock().unwrap();
            let (plan, before_mods, state) = lock.update_state(|document| {
                let (policy, mut state) = policy::decode(document)?;
                if let Some(last) = previous.as_ref() {
                    inputs.previous_tick = Some((
                        last.wall,
                        monotonic.saturating_duration_since(last.monotonic),
                    ));
                    state.current_opening = last.schedule.opening_id;
                    state.last_opening = last.last_opening;
                    state.last_closing_notice = last.last_closing_notice;
                }
                let before_mods = state.mods.clone();
                state.clock = clock.clone();
                let plan = policy.plan(&mut state, wall, &inputs)?;
                state.write_to(document)?;
                Ok((plan, before_mods, state))
            })?;
            let changed = previous
                .as_ref()
                .is_none_or(|last| last.schedule != plan.schedule);
            *clock = state.clock;
            *previous = Some(LastTick {
                wall,
                monotonic,
                schedule: plan.schedule.clone(),
                last_opening: state.last_opening,
                last_closing_notice: state.last_closing_notice,
            });
            Ok((plan, before_mods, state.mods, changed))
        })?;
        if plan.new_opening.is_some() {
            self.changed.notify_one();
        }
        self.record_mod_transition(&before_mods, &after_mods, "policy", None);
        if schedule_changed {
            self.room.record_management(
                "dst.policy.decision",
                json!({"reason": "schedule_changed", "schedule": plan.schedule}),
                "INFO",
                None,
            );
        }
        if let Some(action) = plan.action {
            let check_mods = matches!(action, Action::Start);
            let wake_policy = !matches!(action, Action::Announce { .. });
            let priority_stop = matches!(
                action,
                Action::Stop {
                    reason: StopReason::Schedule,
                    ..
                }
            );
            if permit.is_none() && !priority_stop {
                return Ok(());
            }
            if priority_stop {
                let history = self.operations.lock().unwrap();
                if let Some(operation) = &history.current
                    && matches!(
                        operation.method.as_str(),
                        "stop" | "gentleman_shutdown" | "restart" | "update_mods"
                    )
                    && (self.room.finish_stop_notice()
                        || matches!(operation.method.as_str(), "stop" | "gentleman_shutdown"))
                {
                    return Ok(());
                }
                if self.closing_game.swap(true, Ordering::AcqRel) {
                    return Ok(());
                }
                self.bump_interrupted();
                interrupted = self.interrupted.subscribe();
            }
            let controller = self.clone();
            tokio::spawn(async move {
                let _permit = match permit {
                    Some(permit) => permit,
                    None => match controller.mutation.clone().acquire_owned().await {
                        Ok(permit) => permit,
                        Err(_) => return,
                    },
                };
                let result = controller.action(action, interrupted).await;
                if priority_stop {
                    controller.closing_game.store(false, Ordering::Release);
                }
                if let Err(error) = &result {
                    *controller.error.lock().unwrap() = Some(error.to_string());
                }
                drop(_permit);
                // Failed actions retry on the regular tick.
                if wake_policy && result.is_ok() {
                    if check_mods {
                        controller.mod_check_requested.notify_one();
                    }
                    controller.changed.notify_one();
                }
            });
        }
        Ok(())
    }

    pub(super) async fn action(
        &self,
        action: Action,
        mut interrupted: watch::Receiver<u64>,
    ) -> model::Result<()> {
        let recovering = matches!(action, Action::Start) && self.recovery()?.pending();
        let (method, source, body) = match &action {
            Action::Start => (
                "start",
                if recovering {
                    Source::Recovery
                } else {
                    Source::Schedule
                },
                json!({"action": "start"}),
            ),
            Action::Stop { reason, .. } => (
                "stop",
                if *reason == StopReason::Schedule {
                    Source::Schedule
                } else {
                    Source::ModAuto
                },
                json!({"action": "stop", "reason": reason}),
            ),
            Action::Announce { purpose, .. } => (
                "announce",
                if *purpose == AnnouncementPurpose::Schedule {
                    Source::Schedule
                } else {
                    Source::ModAuto
                },
                json!({"action": "announce", "purpose": purpose}),
            ),
            Action::UpdateMods { attempt } => (
                "update_mods",
                Source::ModAuto,
                json!({"action": "update_mods", "attempt": attempt}),
            ),
            Action::Regenerate {
                expected_sessions,
                idle_since,
                world_day,
                retention_seconds,
            } => (
                "regenerate",
                Source::IdleRegeneration,
                json!({
                    "action": "regenerate",
                    "idle_since": idle_since,
                    "world_day": world_day,
                    "retention_seconds": retention_seconds,
                    "expected_shard_count": expected_sessions.len(),
                }),
            ),
        };
        let pending = if method == "start" {
            self.pending_start.lock().unwrap().take()
        } else {
            if matches!(action, Action::Stop { .. } | Action::UpdateMods { .. }) {
                self.pending_start.lock().unwrap().take();
            }
            None
        };
        let mut context = OperationContext::child_or(pending.as_ref(), source, Layer::Policy);
        if recovering {
            context.source = Source::Recovery;
        }
        if matches!(source, Source::ModAuto)
            && let Some(origin) = self.policy_state()?.mods.origin
        {
            context.parent_id = Some(origin.operation_id);
            context.source = match origin.source {
                ModSource::Rpc => Source::Rpc,
                ModSource::Manual => Source::Manual,
                ModSource::ModAuto => Source::ModAuto,
            };
        }
        let operation = context.status(method, Target::Room);
        let observation = self
            .room
            .begin_operation(&operation, &mut context, "accepted");
        self.room
            .record_management("dst.policy.decision", body, "INFO", Some(&context));
        if let Action::Regenerate {
            expected_sessions, ..
        } = &action
        {
            for (shard, session) in expected_sessions {
                self.room.record_management(
                    "dst.policy.decision",
                    json!({
                        "action": "regenerate",
                        "shard": shard,
                        "expected_session": session,
                    }),
                    "INFO",
                    Some(&context),
                );
            }
        }
        let result = tokio::select! {
            biased;
            _ = interrupted.changed() => Err(Error::new(ErrorCode::Unknown, "scheduled operation was interrupted")),
            result = self.perform_action(action, &context) => result,
        };
        self.room
            .finish_operation(&operation, &context, observation, result.as_ref().copied());
        result.map(|_| ())
    }

    pub(super) async fn perform_action(
        &self,
        action: Action,
        context: &OperationContext,
    ) -> model::Result<&'static str> {
        match action {
            Action::Start => {
                self.start(Some(context)).await?;
            }
            Action::Stop { reason, message } => {
                if let Some(message) = message {
                    self.room.stop_announcement(message, context).await;
                }
                if reason == StopReason::Schedule {
                    self.room
                        .shutdown_priority_in_context(Some(context))
                        .await?;
                    self.record_stop()?;
                } else {
                    self.stop(None, Some(context), None).await?;
                }
            }
            Action::Announce { message, .. } => {
                self.announce(message, context).await?;
            }
            Action::UpdateMods { attempt } => {
                let request = Envelope::new(
                    Target::Room,
                    Request::UpdateMods {
                        restart: false,
                        notice: None,
                    },
                )?;
                let result = self.room.invoke_in_context(request, context).await;
                *self.mod_check.lock().unwrap() = Default::default();
                if let Err(error) = &result
                    && error.cleanup_failed()
                {
                    // Keep the reserved attempt in Updating until the container is recreated.
                    return Err(error.clone());
                }
                if let Err(error) = &result
                    && error.requires_repair()
                {
                    self.start_failed(error, Some(context));
                    self.update_policy("configuration_error", Some(context), |_, state| {
                        // The downloader never started. Keep the request for the repaired room.
                        state.mods.phase = ModPhase::Pending;
                        state.mods.attempts = attempt - 1;
                        state.mods.error = Some(error.to_string());
                        Ok(())
                    })?;
                    return Err(error.clone());
                }
                let outcome = mod_download_outcome(&result);
                let resume_game = self.update_policy(outcome, Some(context), |_, state| {
                    let resume_game = state.mods.resume_game;
                    state.finish_mod_update(
                        Utc::now(),
                        result.as_ref().map(|_| ()).map_err(ToString::to_string),
                    )?;
                    Ok(resume_game)
                })?;
                result?;
                if !resume_game {
                    self.request_exit(0);
                }
                return Ok(outcome);
            }
            Action::Regenerate {
                expected_sessions, ..
            } => {
                let regenerated = self
                    .room
                    .regenerate_if_idle(expected_sessions, self.idle_clock.clone(), context)
                    .await?;
                if !regenerated {
                    return Ok("skipped");
                }
            }
        }
        Ok("completed")
    }

    async fn announce(
        &self,
        message: String,
        context: &OperationContext,
    ) -> model::Result<RoomReply> {
        self.room
            .invoke_in_context(
                Envelope::new(
                    Target::Room,
                    Request::Announce {
                        message,
                        count: 1,
                        interval: 30.0,
                    },
                )?,
                context,
            )
            .await
    }
}

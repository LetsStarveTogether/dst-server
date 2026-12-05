//! The room Agent owns policies and recovery across individual client lifetimes.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, Semaphore, mpsc, oneshot, watch},
    task::JoinSet,
    time::Instant,
};

use crate::{
    driver::DriverOptions,
    model::{self, Envelope, Error, ErrorCode, OperationHistory, Phase, Request, Target},
    operation::{Layer, OperationContext, Source},
    policy::{self, ModPhase, Policy, PolicyState},
    preloader, recovery,
    room::{Room, ShutdownDeadlines, StopReservation, file_error, mod_download_outcome},
    rpc::{self, EventHub},
    status::{AgentStatus, ControlStatus, GameStatus},
};

pub(crate) const CONFIG_EXIT_STATUS: u8 = 78;

pub struct Options {
    pub cluster: PathBuf,
    pub executable: PathBuf,
    pub socket: Option<PathBuf>,
    pub driver: DriverOptions,
}

type ShardGenerations = BTreeMap<String, (String, Option<u64>)>;

struct Controller {
    room: Arc<Room>,
    last_tick: Mutex<Option<(DateTime<Utc>, Instant)>>,
    closing: AtomicBool,
    exit: watch::Sender<Option<u8>>,
    changed: Notify,
    mutation: Arc<Semaphore>,
    interrupted: watch::Sender<u64>,
    closing_game: AtomicBool,
    operations: Mutex<OperationHistory>,
    stable: Mutex<Option<(Vec<model::SessionIdentity>, Instant)>>,
    unhealthy: Mutex<Option<(ShardGenerations, Instant)>>,
    idle_clock: Arc<Mutex<policy::IdleClock>>,
    error: Mutex<Option<String>>,
    mod_check: Mutex<crate::mods::monitor::Check>,
    mod_check_requested: Notify,
    pending_start: Mutex<Option<OperationContext>>,
    observed_schedule: Mutex<Option<policy::ScheduleState>>,
}

impl Controller {
    fn update_policy<T>(
        &self,
        reason: &str,
        context: Option<&OperationContext>,
        update: impl FnOnce(&mut crate::files::RoomLock, &mut PolicyState) -> anyhow::Result<T>,
    ) -> model::Result<T> {
        let (result, before, after) = self.room.with_lock(|lock| {
            let mut state = PolicyState::load(lock)?;
            let before = state.mods.clone();
            let result = update(lock, &mut state)?;
            state.save(lock)?;
            Ok((result, before, state.mods))
        })?;
        self.record_mod_transition(&before, &after, reason, context);
        Ok(result)
    }

    fn record_mod_transition(
        &self,
        before: &policy::ModMaintenance,
        after: &policy::ModMaintenance,
        reason: &str,
        context: Option<&OperationContext>,
    ) {
        let summary = |state: &policy::ModMaintenance| json!({"phase":state.phase,"attempts":state.attempts,"origin":state.origin,"manual":state.manual,"resume_game":state.resume_game,"unavailable":state.phase == ModPhase::Verifying && state.error.is_some()});
        if summary(before) == summary(after) && before.targets == after.targets {
            return;
        }
        let reason = if after.phase == ModPhase::Failed {
            "exhausted"
        } else if matches!(after.phase, ModPhase::Retry { .. }) {
            "retry"
        } else if after.phase == ModPhase::Idle {
            match reason {
                "verification" => "verified",
                "download_completed" => "completed",
                "download_skipped" => "skipped",
                _ => "cancelled",
            }
        } else {
            reason
        };
        self.room.record_management("dst.mod.maintenance", json!({
            "reason":reason,
            "previous_phase":before.phase,"phase":after.phase,"attempts":after.attempts,
            "origin":after.origin.as_ref().or(before.origin.as_ref()),
            "previous_origin":(before.origin != after.origin).then_some(&before.origin),
            "manual":after.manual,"resume_game":after.resume_game,
            "verification_unavailable":after.phase == ModPhase::Verifying && after.error.is_some(),
        }), if after.phase == ModPhase::Failed {"ERROR"} else {"INFO"}, context);
        for id in before
            .targets
            .keys()
            .chain(after.targets.keys())
            .collect::<BTreeSet<_>>()
        {
            let previous = before.targets.get(id);
            let current = after.targets.get(id);
            if previous == current {
                continue;
            }
            for shard in previous
                .into_iter()
                .flat_map(|target| target.shards.iter())
                .chain(current.into_iter().flat_map(|target| target.shards.iter()))
                .collect::<BTreeSet<_>>()
            {
                self.room.record_management("dst.mod.maintenance", json!({
                    "reason":"target_changed","origin":after.origin.as_ref().or(before.origin.as_ref()),
                    "mod_id":id,"shard":shard,
                    "previous_version":previous.filter(|target| target.shards.contains(shard)).map(|target| &target.version),
                    "version":current.filter(|target| target.shards.contains(shard)).map(|target| &target.version),
                }), "INFO", context);
            }
        }
    }

    fn policy(&self) -> model::Result<Policy> {
        Policy::load(self.room.reader()).map_err(file_error)
    }
    fn policy_state(&self) -> model::Result<PolicyState> {
        PolicyState::load(self.room.reader()).map_err(file_error)
    }
    fn recovery(&self) -> model::Result<recovery::RecoveryState> {
        recovery::load(self.room.reader()).map_err(file_error)
    }
    fn request_exit(&self, code: u8) {
        self.closing.store(true, Ordering::Release);
        self.exit.send_if_modified(|current| {
            if current.is_none() {
                *current = Some(code);
                true
            } else {
                false
            }
        });
    }

    fn initialize(&self) -> model::Result<()> {
        let policy = self.room.with_lock(|lock| {
            lock.update_state(|document| {
                let policy = Policy::from_document(document)?;
                PolicyState::from_document(document)?;
                recovery::upgrade(document)?;
                Ok(policy)
            })
            .with_context(|| {
                format!(
                    "initialize {}",
                    lock.directory().join(crate::files::STATE_FILE).display()
                )
            })
            .map_err(crate::configuration::launch_error)
            .map_err(Into::into)
        })?;
        self.update_policy("agent_started", None, |lock, state| {
            if state.has_legacy_activity() {
                crate::configuration::launch_topology(lock)?;
            }
            state.resume_after_restart(Utc::now())?;
            if policy.mod_auto_update {
                Self::inspect_mod_setup(lock, &mut state.mods);
            }
            Ok(())
        })
    }

    fn inspect_mod_setup(lock: &mut crate::files::RoomLock, mods: &mut policy::ModMaintenance) {
        let pending_setup = mods.phase == ModPhase::Pending
            && !mods.manual
            && mods.attempts == 0
            && mods.targets.is_empty()
            && mods.error.is_some();
        if mods.phase != ModPhase::Idle && !pending_setup {
            return;
        }
        match crate::mods::prepare_shared(lock) {
            Ok(setup) if !setup.has_code => *mods = Default::default(),
            result => {
                if !pending_setup {
                    mods.enter_pending();
                }
                mods.error = result.err().map(|error| error.to_string());
            }
        }
    }

    async fn recover(&self, context: Option<&OperationContext>) -> model::Result<()> {
        if self.recovery()?.pending() {
            self.check_start_allowed()?;
            preloader::recover(
                self.room.clone(),
                Duration::from_secs(120),
                context.cloned(),
            )
            .await?;
        }
        Ok(())
    }

    fn status(&self) -> model::Result<Value> {
        let mut status = self.room.status();
        let history = self.operations.lock().unwrap().clone();
        status.operations.current = history.current.or(status.operations.current);
        status.operations.last = history
            .last
            .into_iter()
            .chain(status.operations.last)
            .max_by_key(|operation| operation.completed_at_ns);
        let control = self
            .room
            .reader()
            .read_state()
            .and_then(ControlStatus::from_document)
            .map_err(file_error)?;
        if status.phase == Phase::Stopped
            && (control.recovery.closed.is_some() || control.maintenance.phase == ModPhase::Failed)
        {
            status.phase = Phase::Failed;
        }
        serde_json::to_value(GameStatus {
            room: status,
            agent: AgentStatus {
                control,
                ready: !self.closing.load(Ordering::Acquire),
                requires_container_restart: self.room.requires_container_restart(),
                error: self.error.lock().unwrap().clone(),
                mod_check: self.mod_check.lock().unwrap().clone(),
                telemetry: self.room.telemetry_stats(),
            },
        })
        .map_err(internal)
    }

    async fn invoke(self: &Arc<Self>, envelope: Envelope) -> model::Result<Value> {
        envelope.validate()?;
        let mut interrupted = self.interrupted.subscribe();
        let revision = *interrupted.borrow();
        if matches!(envelope.request, Request::Status {}) {
            return if envelope.target == Target::Room {
                self.status()
            } else {
                self.room.invoke_until_complete(envelope).await
            };
        }
        if self.closing.load(Ordering::Acquire) {
            return Err(Error::new(ErrorCode::NotReady, "Agent is closing the room"));
        }
        if !envelope.request.mutating() {
            return self.room.invoke_until_complete(envelope).await;
        }
        let killing = matches!(envelope.request, Request::Kill {});
        if !killing && self.closing_game.load(Ordering::Acquire) {
            return Err(Error::new(
                ErrorCode::Busy,
                "scheduled room shutdown is pending",
            ));
        }
        if killing {
            self.interrupted
                .send_modify(|revision| *revision = revision.wrapping_add(1));
        }
        let maintenance = self.policy_state()?.mods;
        let configuration_edit = match &envelope.request {
            Request::SetPolicy { .. } => true,
            Request::Configure { .. } | Request::EditConfiguration { .. }
                if maintenance.phase != ModPhase::Updating
                    && self.room.require_stopped().is_ok() =>
            {
                true
            }
            Request::EditConfiguration { changes, unset } => changes
                .iter()
                .map(|(pointer, _)| pointer)
                .chain(unset)
                .all(|pointer| pointer == "/policy" || pointer.starts_with("/policy/")),
            _ => false,
        };
        match &envelope.request {
            Request::UpdateMods { .. } => maintenance.require_manual_update()?,
            Request::Restart { .. } => maintenance.require_game_start()?,
            Request::Start {} | Request::Kill {} => {}
            Request::Stop { .. } if maintenance.phase != ModPhase::Updating => {}
            _ if !configuration_edit
                && !matches!(
                    maintenance.phase,
                    ModPhase::Idle | ModPhase::Verifying | ModPhase::Failed
                ) =>
            {
                return Err(Error::new(
                    ErrorCode::Busy,
                    "room Mod maintenance is pending",
                ));
            }
            _ => {}
        }
        let permit =
            if killing {
                None
            } else {
                Some(self.mutation.clone().try_acquire_owned().map_err(|_| {
                    Error::new(ErrorCode::Busy, "another room operation is running")
                })?)
            };
        let wait = envelope.timeout()?;
        let mut context = OperationContext::new(Source::Rpc, Layer::Request, None)
            .with_request_players(&envelope.request);
        let operation = context.status(envelope.request.method(), envelope.target.clone());
        let (reservation, observation) = {
            let mut history = self.operations.lock().unwrap();
            if self.closing.load(Ordering::Acquire) || !killing && *interrupted.borrow() != revision
            {
                return Err(Error::new(
                    ErrorCode::Unknown,
                    "Agent closed before operation admission",
                ));
            }
            let reservation = match &envelope.request {
                Request::Stop { notice }
                | Request::Restart { notice }
                | Request::UpdateMods { notice, .. } => {
                    Some(self.room.reserve_stop(&context, notice)?)
                }
                _ => None,
            };
            if matches!(
                envelope.request,
                Request::Stop { .. } | Request::Restart { .. } | Request::Kill {}
            ) {
                self.pending_start.lock().unwrap().take();
            }
            let observation = self
                .room
                .begin_operation(&operation, &mut context, "accepted");
            history.current = Some(operation.clone());
            (reservation, observation)
        };
        let controller = self.clone();
        let wake_policy = configuration_edit
            || reservation.is_some()
            || matches!(envelope.request, Request::Start {});
        let check_mods = matches!(
            envelope.request,
            Request::Restart { .. } | Request::SetPolicy { .. }
        );
        let (reply, response) = oneshot::channel();
        tokio::spawn(async move {
            let _permit = permit;
            let result = tokio::select! {
                biased;
                _ = interrupted.changed(), if !killing => Err(Error::new(ErrorCode::Unknown, "operation wait was interrupted by room shutdown")),
                result = controller.execute(envelope, &context, reservation) => result,
            };
            controller.room.finish_operation(
                &operation,
                &context,
                observation,
                result.as_ref().map(|(_, outcome)| *outcome),
            );
            let result = result.map(|(value, _)| value);
            let mut completed = operation;
            completed.complete(&result);
            let mut history = controller.operations.lock().unwrap();
            if history
                .current
                .as_ref()
                .is_some_and(|current| current.id == completed.id)
            {
                history.current = None;
            }
            history.last = Some(completed);
            drop(history);
            drop(_permit);
            if wake_policy {
                if result
                    .as_ref()
                    .is_ok_and(|value| check_mods || value["policy_changed"] == true)
                {
                    controller.mod_check_requested.notify_one();
                }
                controller.changed.notify_one();
            }
            let _ = reply.send(result);
        });
        tokio::time::timeout(wait, response)
            .await
            .map_err(|_| {
                Error::new(
                    ErrorCode::Unknown,
                    "caller wait expired; the Agent still owns the operation",
                )
            })?
            .map_err(|_| {
                Error::new(
                    ErrorCode::Unknown,
                    "operation worker ended before confirmation",
                )
            })?
    }

    async fn execute(
        self: &Arc<Self>,
        mut envelope: Envelope,
        context: &OperationContext,
        reservation: Option<StopReservation>,
    ) -> model::Result<(Value, &'static str)> {
        // The retained worker waits for the room; only invoke applies the caller's deadline.
        envelope.timeout = None;
        let mut outcome = "completed";
        let value = match &envelope.request {
            Request::Start {} => {
                if self.closing.load(Ordering::Acquire) {
                    return Err(Error::new(
                        ErrorCode::Unknown,
                        "Agent closed before Start authorization",
                    ));
                }
                if self.room.status().phase == Phase::Running {
                    outcome = "already_running";
                } else if self
                    .policy()?
                    .schedule_at(Utc::now())
                    .map_err(internal)?
                    .open
                    && self.policy_state()?.mods.require_game_start().is_ok()
                {
                    *self.pending_start.lock().unwrap() = Some(context.clone());
                    outcome = "authorized";
                } else {
                    outcome = "deferred";
                }
                *self.error.lock().unwrap() = None;
                self.status()
            }
            Request::Restart { notice } => {
                let result = self
                    .stop(notice.clone(), Some(context), reservation)
                    .await?;
                let status = self.start(Some(context)).await?;
                Ok(json!({"stopped": result, "restart": status["phase"] == "running"}))
            }
            Request::Kill {} => {
                let result = self.room.invoke_in_context(envelope, context).await;
                if !self.room.requires_container_restart() {
                    self.room
                        .force_fault_in_context(
                            Error::new(
                                ErrorCode::Unknown,
                                "room was forcibly stopped during preparation",
                            ),
                            &BTreeSet::new(),
                            Some(context),
                        )
                        .await?;
                }
                result
            }
            Request::Stop { notice } => {
                let result = self.stop(notice.clone(), Some(context), reservation).await;
                if result.is_ok() {
                    self.request_exit(0);
                }
                result
            }
            Request::UpdateMods { restart, notice } => {
                outcome = "queued";
                self.manual_mod_update(*restart, notice.clone(), Some(context), reservation)
                    .await
            }
            Request::Configure { .. } | Request::EditConfiguration { .. } => {
                let before = self.policy_state()?.mods;
                let result = self.room.invoke_in_context(envelope, context).await;
                self.pending_start.lock().unwrap().take();
                *self.mod_check.lock().unwrap() = Default::default();
                let observed = self.policy_state().map(|state| {
                    self.record_mod_transition(
                        &before,
                        &state.mods,
                        "configuration_changed",
                        Some(context),
                    );
                });
                let result = result?;
                observed?;
                if result["changed"].as_array().is_some_and(|files| {
                    files
                        .iter()
                        .any(|file| file == "mods/dedicated_server_mods_setup.lua")
                }) {
                    self.update_policy("configuration_changed", Some(context), |lock, state| {
                        if Policy::load(lock)?.mod_auto_update {
                            Self::inspect_mod_setup(lock, &mut state.mods);
                        }
                        Ok(())
                    })?;
                }
                Ok(result)
            }
            Request::SetPolicy { .. } => {
                let result = self.room.invoke_in_context(envelope, context).await?;
                self.pending_start.lock().unwrap().take();
                *self.mod_check.lock().unwrap() = Default::default();
                Ok(result)
            }
            _ => self.room.invoke_in_context(envelope, context).await,
        }?;
        Ok((value, outcome))
    }

    fn check_start_allowed(&self) -> model::Result<()> {
        if self.closing.load(Ordering::Acquire) || self.closing_game.load(Ordering::Acquire) {
            return Err(Error::shutdown(ErrorCode::Unknown));
        }
        self.policy_state()?.mods.require_game_start()
    }

    fn start_failed(&self, error: &Error, context: Option<&OperationContext>) {
        if error.is_shutdown() || self.closing_game.load(Ordering::Acquire) {
            return;
        }
        self.room.record_management(
            "dst.policy.decision",
            json!({"reason":"start_failed","error":error}),
            "ERROR",
            context,
        );
        eprintln!("room startup failed: {error} {}", error.details);
        self.request_exit(if error.requires_repair() {
            CONFIG_EXIT_STATUS
        } else {
            1
        });
    }

    async fn start(&self, context: Option<&OperationContext>) -> model::Result<Value> {
        self.check_start_allowed()?;
        if self.room.status().phase == Phase::Running {
            return self.status();
        }
        if !self
            .policy()?
            .schedule_at(Utc::now())
            .map_err(internal)?
            .open
        {
            return self.status();
        }
        self.recover(context)
            .await
            .inspect_err(|error| self.start_failed(error, context))?;
        self.check_start_allowed()?;
        if !self
            .policy()?
            .schedule_at(Utc::now())
            .map_err(internal)?
            .open
        {
            return self.status();
        }
        let closed = self
            .update_policy("game_start", context, |lock, state| {
                if state.closed_activity.is_some() {
                    // The closed world's identity is evidence for cold-start storage validation.
                    crate::configuration::launch_topology(lock)?;
                }
                Ok(state.closed_activity.take())
            })
            .inspect_err(|error| self.start_failed(error, context))?;
        *self.idle_clock.lock().unwrap() = policy::IdleClock::reopen(closed);
        *self.mod_check.lock().unwrap() = Default::default();
        let fallback = OperationContext::new(Source::Recovery, Layer::Policy, None);
        let result = self
            .room
            .invoke_in_context(
                Envelope::new(Target::Room, Request::Start {})?,
                context.unwrap_or(&fallback),
            )
            .await;
        match &result {
            Ok(_) => {
                self.observe_ready(&self.room.status());
                *self.error.lock().unwrap() = None;
            }
            Err(error) => self.start_failed(error, context),
        }
        result
    }

    async fn stop(
        &self,
        notice: Option<model::Countdown>,
        context: Option<&OperationContext>,
        reservation: Option<StopReservation>,
    ) -> model::Result<Value> {
        let fallback = OperationContext::new(Source::AgentShutdown, Layer::Policy, None);
        let context = context.unwrap_or(&fallback);
        let result = if let Some(reservation) = reservation {
            reservation.stop(notice, context).await?
        } else {
            self.room
                .invoke_in_context(
                    Envelope::new(Target::Room, Request::Stop { notice })?,
                    context,
                )
                .await?
        };
        self.record_stop()?;
        Ok(result)
    }

    fn record_stop(&self) -> model::Result<()> {
        *self.stable.lock().unwrap() = None;
        if self.room.requires_container_restart() {
            return Ok(());
        }
        let receipts = self.room.take_shutdown_activity();
        self.update_policy("shutdown", None, |lock, state| {
            let clock = std::mem::take(&mut *self.idle_clock.lock().unwrap());
            if !Policy::load(lock)?.idle_regeneration {
                state.closed_activity = None;
            } else if state.closed_activity.is_none() {
                state.closed_activity = receipts.as_ref().and_then(|all| clock.close(all));
            }
            if state.mods.phase == ModPhase::Updating {
                state.finish_mod_update(
                    Utc::now(),
                    Err("Mod update interrupted by shutdown".into()),
                )?;
            }
            Ok(())
        })
    }

    fn observe_ready(&self, status: &model::RoomStatus) -> Duration {
        let identities: Option<Vec<_>> = status
            .shards
            .iter()
            .map(|shard| shard.identity.clone())
            .collect();
        let mut stable = self.stable.lock().unwrap();
        if let Some((previous, since)) = stable.as_ref()
            && Some(previous) == identities.as_ref()
        {
            return since.elapsed();
        }
        *stable = identities.map(|worlds| (worlds, Instant::now()));
        Duration::ZERO
    }

    fn base_inputs(&self, status: &model::RoomStatus, busy: bool) -> model::Result<policy::Inputs> {
        Ok(policy::Inputs {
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
        })
    }

    async fn inputs(
        &self,
        status: &model::RoomStatus,
        busy: bool,
    ) -> model::Result<policy::Inputs> {
        let mut inputs = self.base_inputs(status, busy)?;
        if inputs.all_ready {
            inputs.mod_targets = self.mod_check.lock().unwrap().targets.clone();
            let _ = self.room.sample_presence(status, &mut inputs).await;
            for shard in &status.shards {
                self.room
                    .observe_presence(shard, inputs.presence.get(&shard.name));
            }
        }
        Ok(inputs)
    }

    fn record_mod_check(
        &self,
        before: &crate::mods::monitor::Check,
        after: &crate::mods::monitor::Check,
    ) {
        if before.error.is_some() != after.error.is_some() {
            self.room.record_management(
                "dst.mod.maintenance",
                json!({"reason":"check_availability","available":after.error.is_none(),"error":after.error}),
                if after.error.is_some() {
                    "WARN"
                } else {
                    "INFO"
                },
                None,
            );
        }
        let ids: BTreeSet<_> = before
            .versions
            .keys()
            .chain(after.versions.keys())
            .chain(before.targets.keys())
            .chain(after.targets.keys())
            .chain(before.unavailable.keys())
            .chain(after.unavailable.keys())
            .collect();
        for id in ids {
            let shards: BTreeSet<_> = before
                .versions
                .get(id)
                .into_iter()
                .chain(after.versions.get(id))
                .flat_map(|versions| versions.loaded.keys())
                .map(|shard| Some(shard.as_str()))
                .chain(std::iter::once(None))
                .collect();
            for shard in shards {
                let summary = |report: &crate::mods::monitor::Check| {
                    let versions = report.versions.get(id);
                    json!({
                        "declared":versions.and_then(|versions| versions.declared.as_ref()).filter(|value| crate::mods::valid_version(value)),
                        "loaded":shard.and_then(|shard| versions.and_then(|versions| versions.loaded.get(shard))).filter(|value| crate::mods::valid_version(value)),
                        "target":report.targets.get(id).map(|target| &target.version),
                        "available":!report.unavailable.contains_key(id) && report.error.is_none(),
                    })
                };
                let current = summary(after);
                if summary(before) != current {
                    self.room.record_management("dst.mod.maintenance", json!({"reason":"check_changed","mod_id":id,"shard":shard,"comparison":current}), "INFO", None);
                }
            }
        }
    }

    async fn check_mods(
        &self,
        client: &std::result::Result<crate::steam::Client, crate::steam::Error>,
    ) {
        let before = self.room.status();
        let history = self.operations.lock().unwrap().clone();
        let Ok(policy) = self.policy() else {
            return;
        };
        let Ok(maintenance) = self.policy_state().map(|state| state.mods) else {
            return;
        };
        if !(policy.mod_auto_update || maintenance.manual)
            || before.phase != Phase::Running
            || history.current.is_some()
            || before.operations.current.is_some()
            || !matches!(maintenance.phase, ModPhase::Idle | ModPhase::Verifying)
        {
            return;
        }
        let result = crate::mods::monitor::check(&self.room, client, &maintenance.targets).await;
        let Ok(permit) = self.mutation.clone().try_acquire_owned() else {
            return;
        };
        if before != self.room.status()
            || history != *self.operations.lock().unwrap()
            || !self.policy().is_ok_and(|current| current == policy)
            || self.closing.load(Ordering::Acquire)
            || !self
                .policy_state()
                .is_ok_and(|state| state.mods == maintenance)
        {
            return;
        }
        let report = result.unwrap_or_else(|error| crate::mods::monitor::Check {
            checked_at: Some(Utc::now()),
            error: Some(error.to_string()),
            ..Default::default()
        });
        if maintenance.phase == ModPhase::Verifying
            && let Err(error) = self.update_policy("verification", None, |_, state| {
                state.verify_mod_update(Utc::now(), report.verification(&maintenance.targets))?;
                Ok(())
            })
        {
            *self.error.lock().unwrap() = Some(error.to_string());
        }
        let previous = std::mem::replace(&mut *self.mod_check.lock().unwrap(), report.clone());
        self.record_mod_check(&previous, &report);
        drop(permit);
        if maintenance.phase == ModPhase::Verifying || previous.targets != report.targets {
            self.changed.notify_one();
        }
    }

    fn health_generations(&self) -> ShardGenerations {
        self.room
            .driver_states()
            .into_iter()
            .map(|(name, state)| (name, (state.process_id, state.generation)))
            .collect()
    }

    async fn tick(self: &Arc<Self>) -> model::Result<()> {
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.room.requires_container_restart() {
            return Ok(());
        }
        let healthy = if self.room.status().phase == Phase::Running {
            let generation = self.health_generations();
            let result = self.room.refresh_health().await;
            if generation != self.health_generations() || self.room.status().phase != Phase::Running
            {
                *self.unhealthy.lock().unwrap() = None;
                *self.stable.lock().unwrap() = None;
                return Ok(());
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
                    json!({"reason":"control_health","healthy":healthy,"error":result.as_ref().err()}),
                    if healthy { "INFO" } else { "WARN" }, None,
                );
            }
            if let Err(error) = result
                && expired
            {
                let controller = self.clone();
                return tokio::spawn(async move {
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
                        json!({"reason":"control_unhealthy","duration_seconds":300,"error":error}),
                        "ERROR",
                        Some(&context),
                    );
                    let failed = error.details["shards"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|name| name.as_str().map(str::to_owned))
                        .collect();
                    let result = controller
                        .room
                        .force_fault_in_context(error, &failed, Some(&context))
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
                .map_err(|_| Error::new(ErrorCode::Internal, "health cleanup worker stopped"))?;
            }
            healthy
        } else {
            *self.unhealthy.lock().unwrap() = None;
            false
        };
        let mut interrupted = self.interrupted.subscribe();
        let revision = *interrupted.borrow();
        let history = self.operations.lock().unwrap().clone();
        let before = self.room.status();
        // Native queries can take seconds. Acquire mutation ownership only once
        // they finish, then discard observations crossed by another operation.
        let observed = if history.current.is_some()
            || before.operations.current.is_some()
            || self.mutation.available_permits() == 0
        {
            self.base_inputs(&before, true)?
        } else {
            self.inputs(&before, false).await?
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
            self.base_inputs(&current, true)?
        };
        if healthy && inputs.all_ready {
            let stable = self.observe_ready(&current);
            if stable >= recovery::STABLE_RESET {
                self.room
                    .with_lock(|lock| recovery::reset_after_stable(lock, stable))?;
            }
        } else {
            *self.stable.lock().unwrap() = None;
        }
        let (plan, before_mods, after_mods) = self.room.with_lock(|lock| {
            let policy = Policy::load(lock)?;
            let mut state = PolicyState::load(lock)?;
            let before_mods = state.mods.clone();
            let wall = Utc::now();
            let monotonic = Instant::now();
            let mut previous = self.last_tick.lock().unwrap();
            inputs.previous_tick = previous
                .map(|(before, instant)| (before, monotonic.saturating_duration_since(instant)));
            let mut clock = self.idle_clock.lock().unwrap();
            state.clock = std::mem::take(&mut *clock);
            let plan = policy.plan(&mut state, wall, &inputs)?;
            *clock = std::mem::take(&mut state.clock);
            if plan.new_opening.is_some() {
                self.changed.notify_one();
            }
            state.save(lock)?;
            *previous = Some((wall, monotonic));
            Ok((plan, before_mods, state.mods))
        })?;
        self.record_mod_transition(&before_mods, &after_mods, "policy", None);
        let schedule_changed = {
            let mut previous = self.observed_schedule.lock().unwrap();
            let changed = previous.as_ref() != Some(&plan.schedule);
            *previous = Some(plan.schedule.clone());
            changed
        };
        if schedule_changed {
            self.room.record_management(
                "dst.policy.decision",
                json!({"reason":"schedule_changed","schedule":plan.schedule}),
                "INFO",
                None,
            );
        }
        if let Some(action) = plan.action {
            let check_mods = matches!(action, policy::Action::Start);
            let wake_policy = !matches!(action, policy::Action::Announce { .. });
            let priority_stop = matches!(
                action,
                policy::Action::Stop {
                    reason: policy::StopReason::Schedule,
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
                        "stop" | "restart" | "update_mods"
                    )
                    && (self.room.finish_stop_notice() || operation.method == "stop")
                {
                    return Ok(());
                }
                if self.closing_game.swap(true, Ordering::AcqRel) {
                    return Ok(());
                }
                self.interrupted
                    .send_modify(|revision| *revision = revision.wrapping_add(1));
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

    async fn action(
        &self,
        action: policy::Action,
        mut interrupted: watch::Receiver<u64>,
    ) -> model::Result<()> {
        let recovering = if matches!(action, policy::Action::Start) {
            self.recovery()?.pending()
        } else {
            false
        };
        let (method, source, body) = match &action {
            policy::Action::Start => (
                "start",
                if recovering {
                    Source::Recovery
                } else {
                    Source::Schedule
                },
                json!({"action":"start"}),
            ),
            policy::Action::Stop { reason, .. } => (
                "stop",
                if *reason == policy::StopReason::Schedule {
                    Source::Schedule
                } else {
                    Source::ModAuto
                },
                json!({"action":"stop","reason":reason}),
            ),
            policy::Action::Announce { purpose, .. } => (
                "announce",
                if *purpose == policy::AnnouncementPurpose::Schedule {
                    Source::Schedule
                } else {
                    Source::ModAuto
                },
                json!({"action":"announce","purpose":purpose}),
            ),
            policy::Action::UpdateMods { attempt } => (
                "update_mods",
                Source::ModAuto,
                json!({"action":"update_mods","attempt":attempt}),
            ),
            policy::Action::Regenerate {
                expected_sessions,
                idle_since,
                world_day,
                retention_seconds,
            } => (
                "regenerate",
                Source::IdleRegeneration,
                json!({"action":"regenerate","idle_since":idle_since,"world_day":world_day,"retention_seconds":retention_seconds,"expected_shard_count":expected_sessions.len()}),
            ),
        };
        let pending = if method == "start" {
            self.pending_start.lock().unwrap().take()
        } else {
            if matches!(
                action,
                policy::Action::Stop { .. } | policy::Action::UpdateMods { .. }
            ) {
                self.pending_start.lock().unwrap().take();
            }
            None
        };
        let mut context = pending.as_ref().map_or_else(
            || OperationContext::new(source, Layer::Policy, None),
            |parent| parent.child(Layer::Policy),
        );
        if recovering {
            context.source = Source::Recovery;
        }
        if matches!(source, Source::ModAuto)
            && let Some(origin) = self.policy_state()?.mods.origin
        {
            context.parent_id = Some(origin.operation_id);
            context.source = match origin.source {
                policy::ModSource::Rpc => Source::Rpc,
                policy::ModSource::Manual => Source::Manual,
                policy::ModSource::ModAuto => Source::ModAuto,
            };
        }
        let operation = context.status(method, Target::Room);
        let observation = self
            .room
            .begin_operation(&operation, &mut context, "accepted");
        self.room
            .record_management("dst.policy.decision", body, "INFO", Some(&context));
        if let policy::Action::Regenerate {
            expected_sessions, ..
        } = &action
        {
            for (shard, session) in expected_sessions {
                self.room.record_management(
                    "dst.policy.decision",
                    json!({"action":"regenerate","shard":shard,"expected_session":session}),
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

    async fn perform_action(
        &self,
        action: policy::Action,
        context: &OperationContext,
    ) -> model::Result<&'static str> {
        match action {
            policy::Action::Start => {
                self.start(Some(context)).await?;
            }
            policy::Action::Stop { reason, message } => {
                if let Some(message) = message {
                    self.room.stop_announcement(message, context).await;
                }
                if reason == policy::StopReason::Schedule {
                    self.room
                        .shutdown_priority_in_context(Some(context))
                        .await?;
                    self.record_stop()?;
                } else {
                    self.stop(None, Some(context), None).await?;
                }
            }
            policy::Action::Announce { message, .. } => {
                self.announce(message, context).await?;
            }
            policy::Action::UpdateMods { attempt } => {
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
            policy::Action::Regenerate {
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

    async fn announce(&self, message: String, context: &OperationContext) -> model::Result<Value> {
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

    async fn manual_mod_update(
        &self,
        restart: bool,
        notice: Option<model::Countdown>,
        context: Option<&OperationContext>,
        reservation: Option<StopReservation>,
    ) -> model::Result<Value> {
        self.update_policy("manual_request", context, |_, state| {
            state
                .mods
                .request(restart, context.map(|ctx| ctx.id.as_str()))
        })?;
        self.pending_start.lock().unwrap().take();
        self.stop(notice, context, reservation).await?;
        Ok(json!({"queued": true, "restart": restart}))
    }

    fn service_stop_plan(
        &self,
        wall: chrono::DateTime<Utc>,
        at: Instant,
    ) -> model::Result<Option<(model::Countdown, Instant)>> {
        let schedule = self.policy()?.schedule_at(wall).map_err(internal)?;
        let scheduled = if schedule.open {
            schedule.next_change
        } else {
            Some(wall)
        };
        let maintenance = match self.policy_state()?.mods.phase {
            ModPhase::Announcing { deadline, .. } => Some(deadline),
            ModPhase::Stopping => Some(wall),
            _ => None,
        };
        Ok(scheduled
            .into_iter()
            .chain(maintenance)
            .min()
            .map(|deadline| {
                let remaining = (deadline - wall).to_std().unwrap_or_default();
                (
                    model::shutdown_notice().expect("default shutdown notice"),
                    at + remaining,
                )
            }))
    }

    fn expedite_shutdown(&self, reason: &str, context: &OperationContext) {
        if self.room.expedite_service_shutdown(reason, context) {
            self.interrupted
                .send_modify(|revision| *revision = revision.wrapping_add(1));
        }
    }

    async fn shutdown_game(
        &self,
        service: Option<ShutdownDeadlines>,
        context: &OperationContext,
    ) -> model::Result<()> {
        let handoff = service.map_or_else(
            || Instant::now() + Duration::from_secs(180),
            |deadlines| deadlines.handoff,
        );
        let permit = self.mutation.clone().acquire_owned();
        tokio::pin!(permit);
        let permit = match tokio::time::timeout_at(handoff, &mut permit).await {
            Ok(result) => result,
            Err(_) => {
                self.expedite_shutdown("handoff_timeout", context);
                permit.await
            }
        }
        .map_err(|_| Error::new(ErrorCode::Internal, "Agent operation queue closed"))?;
        let stopped = if let Some(deadlines) = service {
            self.room.shutdown_service(deadlines, context).await
        } else {
            self.room.shutdown_priority_in_context(Some(context)).await
        };
        drop(permit);
        let faults = self.room.wait_fault_cleanup().await;
        stopped?;
        faults?;
        Ok(())
    }
}

fn internal(error: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Internal, error.to_string())
}

/// Return the supervisor's exit status after reaping every game process.
/// The outer LocalSet is shared with the Cap'n Proto server.
pub async fn run(options: Options) -> Result<u8> {
    let mut termination =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let events = EventHub::default();
    let socket = options
        .socket
        .unwrap_or_else(|| options.cluster.join(".dst-agent.sock"));
    let room = Room::open(
        &options.cluster,
        &options.executable,
        options.driver,
        events.clone(),
        crate::telemetry::TelemetryConfig::for_agent(|name| std::env::var(name).ok())?,
    )?;
    if let Some(ports) = std::env::var_os(crate::deployment::PUBLISHED_PORTS_ENV) {
        let ports = ports
            .to_str()
            .and_then(|ports| serde_json::from_str(ports).ok())
            .ok_or_else(|| {
                Error::configuration(
                    "external_ports",
                    format!(
                        "invalid {} in the room unit",
                        crate::deployment::PUBLISHED_PORTS_ENV
                    ),
                )
            })?;
        room.set_external_ports(ports)?;
    }
    let controller = Arc::new(Controller {
        room: room.clone(),
        last_tick: Mutex::new(None),
        closing: AtomicBool::new(false),
        exit: watch::channel(None).0,
        changed: Notify::new(),
        mutation: Arc::new(Semaphore::new(1)),
        interrupted: watch::channel(0).0,
        closing_game: AtomicBool::new(false),
        operations: Mutex::new(OperationHistory::default()),
        stable: Mutex::new(None),
        unhealthy: Mutex::new(None),
        idle_clock: Arc::default(),
        error: Mutex::new(None),
        mod_check: Mutex::new(Default::default()),
        mod_check_requested: Notify::new(),
        pending_start: Mutex::new(None),
        observed_schedule: Mutex::new(None),
    });
    controller.initialize()?;
    let monitor_controller = controller.clone();
    let mut monitor_task = tokio::spawn(async move {
        let client = crate::mods::proxy_from_env()
            .map_err(|_| {
                crate::steam::Error::Transport(crate::steam::TransportError::Configuration)
            })
            .and_then(|proxy| crate::steam::Client::with_explicit_proxy(proxy.as_deref()));
        let mut interval = tokio::time::interval(crate::mods::monitor::INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = interval.tick() => {},
                _ = monitor_controller.mod_check_requested.notified() => {},
            }
            monitor_controller.check_mods(&client).await;
        }
    });
    let (dispatch, mut requests) = mpsc::channel::<rpc::Incoming>(64);
    let (shutdown, receive_shutdown) = oneshot::channel();
    let server_socket = socket.clone();
    let mut server = tokio::task::spawn_local(async move {
        rpc::serve(&server_socket, dispatch, events, receive_shutdown).await
    });
    let mut room_changes = room.watch();
    let mut requested_exit = controller.exit.subscribe();
    let mut workers = JoinSet::new();
    let mut tick = tokio::time::interval(policy::CHECK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut policy_task = None;
    let mut policy_pending = true;
    let mut exit = 0;
    let mut terminal_error = None;
    let mut shutdown_source = Source::AgentShutdown;
    let mut signal_started = None;
    loop {
        if policy_pending && policy_task.is_none() {
            let controller = controller.clone();
            policy_task = Some(tokio::spawn(async move { controller.tick().await }));
            policy_pending = false;
        }
        tokio::select! {
            _ = requested_exit.changed() => {
                exit = requested_exit.borrow().unwrap_or(0);
                break;
            }
            result = &mut server => {
                terminal_error = result.map_err(anyhow::Error::from).and_then(|result| result.map_err(Into::into)).err();
                exit = 1;
                break;
            }
            _ = interrupt.recv() => { signal_started = Some((Instant::now(), Utc::now())); shutdown_source = Source::Signal; break; },
            _ = termination.recv() => { signal_started = Some((Instant::now(), Utc::now())); shutdown_source = Source::Signal; break; },
            result = &mut monitor_task => {
                terminal_error = Some(match result {
                    Err(error) => error.into(),
                    Ok(()) => anyhow::anyhow!("Workshop monitor stopped unexpectedly"),
                });
                exit = 1;
                break;
            }
            result = async { policy_task.as_mut().unwrap().await }, if policy_task.is_some() => {
                policy_task = None;
                match result {
                    Ok(Err(error)) => {
                        *controller.error.lock().unwrap() = Some(error.to_string());
                    }
                    Ok(Ok(())) => {},
                    Err(error) => { terminal_error = Some(error.into()); exit = 1; break; }
                }
            }
            _ = controller.changed.notified() => policy_pending = true,
            _ = room_changes.changed() => {
                if room.requires_container_restart() { exit = 1; break; }
            }
            _ = workers.join_next(), if !workers.is_empty() => {},
            Some(incoming) = requests.recv() => {
                let controller = controller.clone();
                workers.spawn(async move {
                    let mut reply = incoming.reply;
                    let query = !incoming.request.request.mutating();
                    let result = tokio::select! {
                        biased;
                        _ = reply.closed(), if query => return,
                        result = controller.invoke(incoming.request) => result,
                    };
                    let _ = reply.send(result);
                });
            }
            _ = tick.tick() => {
                if room.requires_container_restart() {
                    exit = 1;
                    break;
                }
                policy_pending = true;
            }
        }
    }
    controller.closing.store(true, Ordering::Release);
    controller.pending_start.lock().unwrap().take();
    let mut shutdown_context = OperationContext::new(shutdown_source, Layer::Policy, None);
    let shutdown_operation = shutdown_context.status("agent_shutdown", Target::Room);
    let shutdown_observation =
        room.begin_operation(&shutdown_operation, &mut shutdown_context, "accepted");
    let service = signal_started.map(|(start, wall)| {
        let deadlines = ShutdownDeadlines::new(start);
        room.begin_service_shutdown(deadlines);
        let plan = match controller.service_stop_plan(wall, start) {
            Ok(plan) => plan,
            Err(error) => {
                terminal_error.get_or_insert_with(|| error.into());
                None
            }
        };
        room.set_service_stop_plan(plan, &shutdown_context);
        deadlines
    });
    let finish = async {
        if !monitor_task.is_finished() {
            monitor_task.abort();
            let _ = monitor_task.await;
        }
        if let Some(task) = policy_task {
            task.abort();
            let _ = task.await;
        }
        let stopped = controller.shutdown_game(service, &shutdown_context).await;
        if let Err(error) = stopped {
            exit = 1;
            terminal_error.get_or_insert_with(|| error.into());
            let _ = room
                .invoke_in_context(
                    Envelope::new(Target::Room, Request::Kill {})?,
                    &shutdown_context,
                )
                .await;
        }
        if room.requires_container_restart() && exit == 0 {
            exit = 1;
        }
        if *controller.exit.borrow() == Some(CONFIG_EXIT_STATUS) {
            exit = CONFIG_EXIT_STATUS;
        }
        for state in room.driver_states().values() {
            if let Some(error) = room.missing_world_file(state) {
                eprintln!("{error}");
                exit = CONFIG_EXIT_STATUS;
            }
        }
        let recorded = if exit != 0 {
            room.finish_failure()
        } else if !room.driver_states().is_empty() {
            controller.record_stop()
        } else {
            Ok(())
        };
        if let Err(error) = recorded {
            terminal_error.get_or_insert_with(|| error.into());
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while workers.join_next().await.is_some() {}
        })
        .await;
        let shutdown_error = (terminal_error.is_some() || exit != 0)
            .then(|| Error::new(ErrorCode::Internal, "Agent shutdown failed"));
        room.finish_operation(
            &shutdown_operation,
            &shutdown_context,
            shutdown_observation,
            shutdown_error.as_ref().map_or(Ok("completed"), Err),
        );
        if let Err(error) = room.close_telemetry().await {
            eprintln!("warning: {error}: {}", error.details);
        }
        let _ = shutdown.send(());
        if !server.is_finished() {
            let _ = server.await;
        }
        workers.abort_all();
        while workers.join_next().await.is_some() {}
        if let Some(error) = terminal_error {
            if exit != CONFIG_EXIT_STATUS {
                return Err(error);
            }
            eprintln!("room cleanup: {error:#}");
        }
        Ok(exit)
    };
    tokio::pin!(finish);
    let enforce = async {
        if let Some(deadlines) = service {
            room.enforce_service_deadlines(deadlines, &shutdown_context)
                .await;
        }
        std::future::pending::<()>().await;
    };
    tokio::pin!(enforce);
    let mut expedited = false;
    loop {
        tokio::select! {
            result = &mut finish => return result,
            _ = &mut enforce => unreachable!(),
            _ = termination.recv() => {
                if !expedited { controller.expedite_shutdown("subsequent_signal", &shutdown_context); expedited = true; }
            }
            _ = interrupt.recv() => {
                if !expedited { controller.expedite_shutdown("subsequent_signal", &shutdown_context); expedited = true; }
            }
            Some(incoming) = requests.recv() => {
                let _ = incoming.reply.send(controller.invoke(incoming.request).await);
            }
        }
    }
}

#[cfg(test)]
mod tests;

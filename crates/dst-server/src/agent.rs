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
    signal::unix::{Signal, SignalKind, signal},
    sync::{Notify, Semaphore, mpsc, oneshot, watch},
    task::{JoinHandle, JoinSet},
    time::Instant,
};

use crate::{
    driver::DriverOptions,
    model::{self, Envelope, Error, ErrorCode, OperationHistory, Phase, Request, Target},
    operation::{Layer, OperationContext, Source},
    output,
    policy::{self, ModPhase, Policy, PolicyState},
    preloader, recovery,
    room::{Room, RoomReply, ShutdownDeadlines, StopReservation, file_error, mod_download_outcome},
    rpc::{self, EventHub},
    status::{AgentStatus, ControlStatus, GameStatus},
};

mod dispatch;
mod mods;
mod policy_loop;
#[cfg(test)]
mod tests;

pub(crate) const CONFIG_EXIT_STATUS: u8 = 78;

pub struct Options {
    pub cluster: PathBuf,
    pub executable: PathBuf,
    pub socket: Option<PathBuf>,
    pub driver: DriverOptions,
}

type ShardGenerations = BTreeMap<String, (String, Option<u64>)>;

struct LastTick {
    wall: DateTime<Utc>,
    monotonic: Instant,
    schedule: policy::ScheduleState,
    last_opening: Option<DateTime<Utc>>,
    last_closing_notice: Option<policy::ClosingNotice>,
}

struct Controller {
    room: Arc<Room>,
    last_tick: Mutex<Option<LastTick>>,
    closing: AtomicBool,
    cached_control: Mutex<Option<ControlStatus>>,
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
}

impl Controller {
    fn new(room: Arc<Room>) -> Arc<Self> {
        Arc::new(Self {
            room,
            last_tick: Mutex::new(None),
            closing: AtomicBool::new(false),
            cached_control: Mutex::default(),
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
        })
    }

    fn bump_interrupted(&self) {
        self.interrupted
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    fn schedule_open(&self) -> model::Result<bool> {
        Ok(self
            .policy()?
            .schedule_at(Utc::now())
            .map_err(Error::internal)?
            .open)
    }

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
                let (policy, _) = policy::decode(document)?;
                recovery::upgrade(document)?;
                policy.write_to(document)?;
                if document.get("template").is_some_and(Value::is_null) {
                    document.remove("template");
                }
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
        })?;
        self.read_control(Utc::now()).map(drop)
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

    fn read_control(&self, now: DateTime<Utc>) -> model::Result<ControlStatus> {
        let document = self.room.reader().read_state().map_err(file_error)?;
        let control = ControlStatus::from_document(&document, now).map_err(file_error)?;
        *self.cached_control.lock().unwrap() = Some(control.clone());
        Ok(control)
    }

    fn status(&self) -> model::Result<GameStatus> {
        let mut status = self.room.status();
        let history = self.operations.lock().unwrap().clone();
        status.operations.current = history.current.or(status.operations.current);
        status.operations.last = history
            .last
            .into_iter()
            .chain(status.operations.last)
            .max_by_key(|operation| operation.completed_at_ns);
        let ready = !self.closing.load(Ordering::Acquire);
        let control = if ready {
            self.read_control(Utc::now())?
        } else {
            self.cached_control.lock().unwrap().clone().ok_or_else(|| {
                Error::new(ErrorCode::NotReady, "Agent has not initialized room status")
            })?
        };
        if status.phase == Phase::Stopped
            && (control.recovery.closed.is_some() || control.maintenance.phase == ModPhase::Failed)
        {
            status.phase = Phase::Failed;
        }
        Ok(GameStatus {
            room: status,
            agent: AgentStatus {
                control,
                ready,
                requires_container_restart: self.room.requires_container_restart(),
                error: self.error.lock().unwrap().clone(),
                mod_check: self.mod_check.lock().unwrap().clone(),
                telemetry: self.room.telemetry_stats(),
            },
        })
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
            json!({"reason": "start_failed", "error": error}),
            "ERROR",
            context,
        );
        output::progress(format_args!(
            "room startup failed: {error} {}",
            error.details()
        ));
        self.request_exit(if error.requires_repair() {
            CONFIG_EXIT_STATUS
        } else {
            1
        });
    }

    async fn start(&self, context: Option<&OperationContext>) -> model::Result<Phase> {
        self.check_start_allowed()?;
        if self.room.status().phase == Phase::Running || !self.schedule_open()? {
            return Ok(self.status()?.room.phase);
        }
        self.recover(context)
            .await
            .inspect_err(|error| self.start_failed(error, context))?;
        self.check_start_allowed()?;
        if !self.schedule_open()? {
            return Ok(self.status()?.room.phase);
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
        self.room
            .invoke_in_context(
                Envelope::new(Target::Room, Request::Start {})?,
                context.unwrap_or(&fallback),
            )
            .await
            .inspect_err(|error| self.start_failed(error, context))?;
        let status = self.room.status();
        self.observe_ready(&status);
        *self.error.lock().unwrap() = None;
        Ok(status.phase)
    }

    async fn stop(
        &self,
        notice: Option<model::Countdown>,
        context: Option<&OperationContext>,
        reservation: Option<StopReservation>,
    ) -> model::Result<RoomReply> {
        let fallback = OperationContext::new(Source::AgentShutdown, Layer::Policy, None);
        let context = context.unwrap_or(&fallback);
        let result = if let Some(reservation) = reservation {
            reservation.stop(Request::Stop { notice }, context).await?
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

    fn service_stop_plan(
        &self,
        wall: DateTime<Utc>,
        at: Instant,
    ) -> model::Result<Option<(model::Countdown, Instant)>> {
        let control = self.read_control(wall)?;
        let schedule = control.schedule;
        let scheduled = if schedule.open {
            schedule.next_change
        } else {
            Some(wall)
        };
        let maintenance = match control.maintenance.phase {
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
            self.bump_interrupted();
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

async fn recv_signal(termination: &mut Signal, interrupt: &mut Signal) {
    tokio::select! {
        _ = termination.recv() => {},
        _ = interrupt.recv() => {},
    }
}

struct ShutdownRun {
    controller: Arc<Controller>,
    room: Arc<Room>,
    monitor_task: JoinHandle<()>,
    policy_task: Option<JoinHandle<model::Result<()>>>,
    service: Option<ShutdownDeadlines>,
    shutdown_context: OperationContext,
    shutdown_operation: model::OperationStatus,
    shutdown_observation: Option<crate::observability::OperationObservation>,
    workers: JoinSet<()>,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<model::Result<()>>,
    exit: u8,
    terminal_error: Option<anyhow::Error>,
}

async fn finish_run(mut state: ShutdownRun) -> Result<u8> {
    if !state.monitor_task.is_finished() {
        state.monitor_task.abort();
        let _ = state.monitor_task.await;
    }
    if let Some(task) = state.policy_task {
        task.abort();
        let _ = task.await;
    }
    let stopped = state
        .controller
        .shutdown_game(state.service, &state.shutdown_context)
        .await;
    if let Err(error) = stopped {
        state.exit = 1;
        state.terminal_error.get_or_insert_with(|| error.into());
        let _ = state
            .room
            .invoke_in_context(
                Envelope::new(Target::Room, Request::Kill {})?,
                &state.shutdown_context,
            )
            .await;
    }
    if state.room.requires_container_restart() && state.exit == 0 {
        state.exit = 1;
    }
    if *state.controller.exit.borrow() == Some(CONFIG_EXIT_STATUS) {
        state.exit = CONFIG_EXIT_STATUS;
    }
    for driver_state in state.room.driver_states().values() {
        if let Some(error) = state.room.missing_world_file(driver_state) {
            output::progress(format_args!("{error}"));
            state.exit = CONFIG_EXIT_STATUS;
        }
    }
    let recorded = if state.exit != 0 {
        state.room.finish_failure()
    } else if !state.room.driver_states().is_empty() {
        state.controller.record_stop()
    } else {
        Ok(())
    };
    if let Err(error) = recorded {
        state.terminal_error.get_or_insert_with(|| error.into());
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while state.workers.join_next().await.is_some() {}
    })
    .await;
    let shutdown_error = (state.terminal_error.is_some() || state.exit != 0)
        .then(|| Error::new(ErrorCode::Internal, "Agent shutdown failed"));
    state.room.finish_operation(
        &state.shutdown_operation,
        &state.shutdown_context,
        state.shutdown_observation,
        shutdown_error.as_ref().map_or(Ok("completed"), Err),
    );
    if let Err(error) = state.room.close_telemetry().await {
        output::progress(format_args!("warning: {error}: {}", error.details()));
    }
    let _ = state.shutdown.send(());
    if !state.server.is_finished() {
        let _ = state.server.await;
    }
    state.workers.shutdown().await;
    if let Some(error) = state.terminal_error {
        if state.exit != CONFIG_EXIT_STATUS {
            return Err(error);
        }
        output::progress(format_args!("room cleanup: {error:#}"));
    }
    Ok(state.exit)
}

/// Return the supervisor's exit status after reaping every game process.
/// The outer LocalSet is shared with the Cap'n Proto server.
pub async fn run(options: Options) -> Result<u8> {
    let mut termination = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let events = EventHub::default();
    let socket = options
        .socket
        .unwrap_or_else(|| options.cluster.join(crate::files::AGENT_SOCKET));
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
    let controller = Controller::new(room.clone());
    controller.initialize()?;
    let monitor_controller = controller.clone();
    let mut monitor_task = tokio::spawn(async move {
        let client = crate::mods::proxy_from_env()
            .map_err(|_| {
                crate::steam::Error::Transport(crate::steam::TransportError::Configuration)
            })
            .and_then(|proxy| crate::steam::SteamClient::with_explicit_proxy(proxy.as_deref()));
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
            _ = recv_signal(&mut termination, &mut interrupt) => {
                signal_started = Some((Instant::now(), Utc::now()));
                shutdown_source = Source::Signal;
                break;
            }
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
    let finish = finish_run(ShutdownRun {
        controller: controller.clone(),
        room: room.clone(),
        monitor_task,
        policy_task,
        service,
        shutdown_context: shutdown_context.clone(),
        shutdown_operation,
        shutdown_observation,
        workers,
        shutdown,
        server,
        exit,
        terminal_error,
    });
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
            _ = recv_signal(&mut termination, &mut interrupt) => {
                if !expedited {
                    controller.expedite_shutdown("subsequent_signal", &shutdown_context);
                    expedited = true;
                }
            }
            Some(incoming) = requests.recv() => {
                let _ = incoming.reply.send(controller.invoke(incoming.request).await);
            }
        }
    }
}

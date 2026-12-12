//! One room owns every configured shard and each accepted operation until completion.

use crate::{
    configuration::{self, Cluster},
    driver::{
        Driver, DriverControl, DriverError, DriverErrorCode, DriverEvents, DriverOptions,
        DriverState,
    },
    files::{RoomLock, RoomReader},
    model::*,
    operation::{Layer, OperationCompletion, OperationContext, Source, timestamp},
    permissions::OfflinePermission,
    recovery::{self, FailureStage, FailureTrigger, FailureTriggerKind},
    rpc::{EventHub, StreamKind},
    telemetry::{LogEvent, TelemetryConfig},
};
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError, watch},
    time::{Instant, sleep, timeout},
};

const COMMAND: Duration = Duration::from_secs(120);
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(5);

mod configuration_edits;
mod failure;
mod players;
mod readiness;
mod reply;
mod telemetry;
#[cfg(test)]
mod tests;
pub use self::configuration_edits::RoomConfiguration;
use self::failure::RunAttempt;
pub use self::reply::*;
use self::telemetry::RoomTelemetry;
pub use self::telemetry::{ReceiverStats, StreamLoss, TelemetryClose, TelemetryStats};
mod shutdown;
mod worlds;
pub(crate) use shutdown::{ShutdownDeadlines, StopIntent, StopReservation};

struct IdleRegeneration {
    expected_sessions: BTreeMap<String, String>,
    clock: Arc<Mutex<crate::policy::IdleClock>>,
}

enum PreparedMutation {
    ReservedStop(StopReservation),
    ReservedKill(OwnedSemaphorePermit),
    IdleRegeneration(IdleRegeneration),
}

fn interrupted_by_shutdown(error: Error) -> Error {
    if error.is_shutdown() {
        Error::shutdown(ErrorCode::Unknown)
    } else {
        error
    }
}

pub(crate) fn mod_download_outcome(result: &Result<RoomReply>) -> &'static str {
    match result {
        Ok(RoomReply::Downloaded(download)) if download.download_completed => "download_completed",
        Ok(_) => "download_skipped",
        Err(_) => "download_failed",
    }
}

pub(super) struct ObservedOperation {
    operation: OperationStatus,
    observation: Option<crate::observability::OperationObservation>,
}

enum StartOutcome {
    Ready,
    Cancelled,
}

pub struct StoppedOperation {
    room: Arc<Room>,
    _permit: OwnedSemaphorePermit,
    interrupted: watch::Receiver<u64>,
}

impl StoppedOperation {
    pub(crate) fn reader(&self) -> &RoomReader {
        self.room.reader()
    }

    pub fn directory(&self) -> &Path {
        &self.room.directory
    }
    pub fn executable(&self) -> &Path {
        &self.room.executable
    }
    pub(crate) fn with_lock<T>(
        &self,
        callback: impl FnOnce(&mut RoomLock) -> anyhow::Result<T>,
    ) -> Result<T> {
        self.room.with_lock(callback)
    }
    pub(crate) fn record_native_error(
        &self,
        shard: &str,
        command: &str,
        error: &Error,
        exit: Option<&crate::process::ExitSummary>,
    ) {
        self.room.record_management("dst.recovery.transition", json!({"stage":"preloader_failed","source":"recovery","shard":shard,"command":command,"error":error,"exit":exit}), "ERROR", None);
    }
    pub(crate) fn record_target(
        &self,
        target: &recovery::FixedTarget,
        context: Option<&OperationContext>,
    ) {
        self.room.record_management(
            "dst.recovery.transition",
            json!({"stage":"prepare_target","target":target}),
            "WARN",
            context,
        );
    }
    pub(crate) fn record_prepared(&self, target: &recovery::FixedTarget) -> Result<()> {
        self.check_interrupted()?;
        self.with_lock(|lock| {
            Ok(recovery::mark_prepared(lock, target).map_err(configuration::launch_error)?)
        })?;
        self.room.record_management(
            "dst.recovery.transition",
            json!({"stage":"rollback_completed"}),
            "INFO",
            None,
        );
        Ok(())
    }
    pub(crate) fn check_interrupted(&self) -> Result<()> {
        if self.interrupted.has_changed().unwrap_or(true)
            || self.room.service_shutdown.borrow().is_some()
        {
            return Err(Error::shutdown(ErrorCode::Unknown));
        }
        self.room.ensure_launch_allowed()
    }
    pub(crate) async fn interrupted(&self) {
        let mut interrupted = self.interrupted.clone();
        let mut service = self.room.service_shutdown.subscribe();
        tokio::select! {
            _ = interrupted.changed() => {},
            _ = service.wait_for(Option::is_some) => {},
        }
    }
    pub(crate) fn spawn_driver(
        &self,
        cluster: &Cluster,
        shard: &str,
        nonce: &str,
        arguments: Vec<std::ffi::OsString>,
    ) -> Result<Driver> {
        let _drivers = self.room.drivers.lock().unwrap();
        self.check_interrupted()?;
        Driver::spawn(
            self.reader(),
            cluster,
            self.executable(),
            shard,
            nonce,
            arguments,
            None,
        )
    }
}

pub struct Room {
    directory: PathBuf,
    cluster_name: String,
    executable: PathBuf,
    shard_executables: BTreeMap<String, PathBuf>,
    runtime: tokio::runtime::Handle,
    reader: RoomReader,
    lock: Mutex<Option<RoomLock>>,
    cluster: Mutex<Cluster>,
    options: DriverOptions,
    ports: Mutex<BTreeMap<String, u16>>,
    drivers: Mutex<BTreeMap<String, Driver>>,
    attempt: Mutex<Option<RunAttempt>>,
    status: watch::Sender<RoomStatus>,
    mutation: Arc<Semaphore>,
    requests: Arc<Semaphore>,
    interrupted: watch::Sender<u64>,
    restart_required: AtomicBool,
    shutdown_pending: AtomicU64,
    service_shutdown: watch::Sender<Option<ShutdownDeadlines>>,
    shutdown_expedited: AtomicBool,
    stop_intent: watch::Sender<Option<StopIntent>>,
    fault_cleanup: Mutex<Option<watch::Receiver<Option<Result<StopResult>>>>>,
    telemetry: Arc<RoomTelemetry>,
    relays: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    telemetry_close: Mutex<Option<watch::Receiver<Option<Result<TelemetryClose>>>>>,
}

impl Room {
    /// Open the room on the current Tokio runtime and initialize its activity recorder.
    pub async fn open(
        directory: impl AsRef<Path>,
        executable: impl AsRef<Path>,
        options: DriverOptions,
        events: EventHub,
        mut telemetry: TelemetryConfig,
    ) -> Result<Arc<Self>> {
        let lock = configuration::lock_for_launch(directory.as_ref())?;
        let cluster = configuration::launch_topology(&lock)?;
        options.validate_live().map_err(Error::requiring_repair)?;
        let initial = RoomStatus {
            phase: Phase::Stopped,
            master: cluster.master().name.clone(),
            shards: shard_statuses(&cluster, Phase::Stopped),
            operations: OperationHistory::default(),
            error: None,
        };
        let (status, _) = watch::channel(initial);
        let (interrupted, _) = watch::channel(0);
        let cluster_name = telemetry.bind_room(executable.as_ref(), &cluster.directory);
        crate::telemetry::validate_context(
            &telemetry.resource,
            &cluster_name,
            cluster.shards.iter().map(|shard| shard.name.as_str()),
        )
        .map_err(Error::requiring_repair)?;
        let recorder = crate::activity::Recorder::start(&lock, options.recording.statistics).await;
        let telemetry = Arc::new(RoomTelemetry::new(telemetry, events, recorder));
        Ok(Arc::new(Self {
            cluster_name,
            directory: cluster.directory.clone(),
            executable: executable.as_ref().to_owned(),
            shard_executables: BTreeMap::new(),
            runtime: tokio::runtime::Handle::current(),
            reader: RoomReader::try_clone(&lock).map_err(configuration::launch_error)?,
            lock: Mutex::new(Some(lock)),
            cluster: Mutex::new(cluster),
            options,
            ports: Mutex::new(BTreeMap::new()),
            drivers: Mutex::new(BTreeMap::new()),
            attempt: Mutex::new(None),
            status,
            mutation: Arc::new(Semaphore::new(1)),
            requests: Arc::new(Semaphore::new(64)),
            interrupted,
            restart_required: AtomicBool::new(false),
            shutdown_pending: AtomicU64::new(0),
            service_shutdown: watch::channel(None).0,
            shutdown_expedited: AtomicBool::new(false),
            stop_intent: watch::channel(None).0,
            fault_cleanup: Mutex::new(None),
            telemetry,
            relays: Mutex::new(Vec::new()),
            telemetry_close: Mutex::new(None),
        }))
    }

    pub(crate) fn record_management(
        &self,
        event: &str,
        body: Value,
        severity: &str,
        context: Option<&OperationContext>,
    ) {
        let mut log = LogEvent::new(event, body, severity);
        log.attributes
            .insert("dst.cluster.name".into(), json!(self.cluster_name));
        if let Some(context) = context {
            log.correlate(context);
        }
        self.telemetry.publish(&log, StreamKind::Lifecycle);
    }

    pub(crate) fn begin_operation(
        &self,
        operation: &OperationStatus,
        context: &mut OperationContext,
        stage: &str,
    ) -> Option<crate::observability::OperationObservation> {
        context.started = std::time::Instant::now();
        let shard = match &operation.target {
            Target::Shard(shard) => Some(shard.as_str()),
            Target::Room => None,
        };
        let observation = self.telemetry.observer.as_ref().and_then(|observer| {
            let session = if observer.tracing_enabled() {
                self.driver(shard.unwrap_or(&self.master()))
                    .ok()
                    .and_then(|driver| driver.watch().borrow().session_id.clone())
            } else if matches!(context.layer, Layer::Room) {
                None
            } else {
                return None;
            };
            Some(observer.begin_context_operation(
                &self.cluster_name,
                shard,
                &operation.method,
                session.as_deref(),
                context,
            ))
        });
        self.record_operation(operation, context, stage, None);
        observation
    }

    pub(crate) fn finish_operation(
        &self,
        operation: &OperationStatus,
        context: &OperationContext,
        observation: Option<crate::observability::OperationObservation>,
        result: std::result::Result<&'static str, &Error>,
    ) {
        let completion = OperationCompletion::from(result);
        self.record_operation(operation, context, "finished", Some(completion));
        if let Some(observation) = observation {
            observation.finish_with(completion);
        }
    }

    pub(super) fn start_observed(
        &self,
        method: &str,
        context: &mut OperationContext,
    ) -> ObservedOperation {
        let operation = context.status(method, Target::Room);
        let observation = self.begin_operation(&operation, context, "started");
        ObservedOperation {
            operation,
            observation,
        }
    }

    pub(super) fn finish_observed<T>(
        &self,
        observed: ObservedOperation,
        context: &OperationContext,
        result: &Result<T>,
    ) {
        self.finish_operation(
            &observed.operation,
            context,
            observed.observation,
            result.as_ref().map(|_| "completed"),
        );
    }

    fn record_operation(
        &self,
        operation: &OperationStatus,
        context: &OperationContext,
        stage: &str,
        completion: Option<OperationCompletion<'_>>,
    ) {
        let error = completion.and_then(|completion| completion.error);
        let mut body = json!({
            "method":operation.method,"target":operation.target,"phase":stage,
            "started_at_ns":operation.started_at_ns,
            "completed_at_ns":completion.map(|_| timestamp()),
            "duration_seconds":completion.map(|_| context.started.elapsed().as_secs_f64()),
            "outcome":completion.map(|completion| completion.outcome),
            "error_code":error.map(|error| error.code),
        });
        for (role, userid) in &context.player_roles {
            body[*role] = json!(userid);
        }
        self.record_management(
            "dst.server.operation",
            body,
            if error.is_some() { "WARN" } else { "INFO" },
            Some(context),
        );
    }

    pub async fn while_stopped(self: &Arc<Self>) -> Result<StoppedOperation> {
        let interrupted = self.interrupted.subscribe();
        self.ensure_open()?;
        let permit = self
            .mutation
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::new(ErrorCode::Busy, "another room operation is running"))?;
        self.ensure_open()?;
        if interrupted.has_changed().unwrap_or(true) {
            return Err(Error::shutdown(ErrorCode::Unknown));
        }
        self.require_stopped()?;
        for driver in self.drivers().values() {
            if !driver.wait().await.map_err(driver_error)?.output_drained {
                return Err(Error::new(
                    ErrorCode::NotReady,
                    "previous game output did not drain",
                ));
            }
        }
        Ok(StoppedOperation {
            room: self.clone(),
            _permit: permit,
            interrupted,
        })
    }
    pub fn driver_states(&self) -> BTreeMap<String, DriverState> {
        self.drivers()
            .into_iter()
            .map(|(name, driver)| (name, driver.snapshot()))
            .collect()
    }
    pub(crate) fn take_shutdown_activity(
        &self,
    ) -> Option<BTreeMap<String, (chrono::DateTime<chrono::Utc>, crate::policy::Presence)>> {
        // Drain every shard, including when a sibling lacks its final observation.
        let receipts: BTreeMap<_, _> = self
            .drivers()
            .into_iter()
            .filter_map(|(name, driver)| Some((name, driver.take_shutdown_activity()?)))
            .collect();
        let expected = self.status().shards;
        (receipts.len() == expected.len()
            && expected
                .iter()
                .all(|shard| receipts.contains_key(&shard.name)))
        .then_some(receipts)
    }

    pub fn status(&self) -> RoomStatus {
        self.status.borrow().clone()
    }
    pub fn watch(&self) -> watch::Receiver<RoomStatus> {
        self.status.subscribe()
    }
    pub fn requires_container_restart(&self) -> bool {
        self.restart_required.load(Ordering::Acquire)
    }
    fn ensure_launch_allowed(&self) -> Result<()> {
        if self.requires_container_restart() {
            return Err(Error::new(
                ErrorCode::NotReady,
                "the room container must be recreated before launching another process",
            ));
        }
        Ok(())
    }
    /// Read files from the directory opened for this room.
    pub fn reader(&self) -> &RoomReader {
        &self.reader
    }
    pub(crate) fn with_lock<T>(
        &self,
        callback: impl FnOnce(&mut RoomLock) -> anyhow::Result<T>,
    ) -> Result<T> {
        let mut lock = self.lock.lock().unwrap();
        callback(
            lock.as_mut()
                .expect("room lock is held while the room exists"),
        )
        .map_err(file_error)
    }
    pub fn set_external_ports(&self, ports: BTreeMap<String, u16>) -> Result<()> {
        self.require_stopped()?;
        let names: BTreeSet<_> = self
            .cluster
            .lock()
            .unwrap()
            .shards
            .iter()
            .map(|shard| shard.name.clone())
            .collect();
        if ports.keys().cloned().collect::<BTreeSet<_>>() != names
            || ports.values().any(|port| *port == 0)
        {
            return Err(Error::configuration(
                "external_ports",
                format!(
                    "{} must identify every configured shard",
                    crate::deployment::PUBLISHED_PORTS_ENV
                ),
            ));
        }
        *self.ports.lock().unwrap() = ports;
        Ok(())
    }

    pub fn require_stopped(&self) -> Result<()> {
        let drivers = self.drivers.lock().unwrap();
        if drivers.values().any(|driver| driver.snapshot().running) {
            Err(Error::new(
                ErrorCode::Busy,
                "all game processes must be stopped",
            ))
        } else if drivers.values().any(|driver| {
            driver
                .snapshot()
                .exit
                .as_ref()
                .is_none_or(|exit| !exit.output_drained)
        }) {
            Err(Error::new(
                ErrorCode::NotReady,
                "previous game output did not drain",
            ))
        } else {
            Ok(())
        }
    }
    pub(crate) fn drivers(&self) -> BTreeMap<String, Driver> {
        self.drivers.lock().unwrap().clone()
    }
    fn driver(&self, name: &str) -> Result<Driver> {
        self.drivers
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| {
                Error::new(ErrorCode::NotReady, "shard process is stopped")
                    .with_details(json!({"shard":name}))
            })
    }
    fn master(&self) -> String {
        self.cluster.lock().unwrap().master().name.clone()
    }
    fn set_phase(&self, phase: Phase, error: Option<Error>) {
        self.status.send_modify(|status| {
            status.phase = phase;
            status.error = error.clone();
            for shard in &mut status.shards {
                shard.phase = phase;
            }
        });
        self.publish_status();
    }
    fn publish_status(&self) {
        let events = &self.telemetry.local.events;
        if events.has_subscribers(StreamKind::Lifecycle) {
            events.publish(StreamKind::Lifecycle, &json!({"event":"room_status", "status":self.status(), "observed_timestamp_ns":timestamp()}));
        }
    }
    fn record_admin_operation(
        &self,
        operation: &OperationStatus,
        envelope: &Envelope,
        result: &Result<RoomReply>,
        context: &OperationContext,
    ) {
        if !matches!(
            envelope.request,
            Request::Kick { .. }
                | Request::Ban { .. }
                | Request::Unban { .. }
                | Request::SetAdmin { .. }
                | Request::Whitelist { .. }
                | Request::Unwhitelist { .. }
        ) {
            return;
        }
        let Ok(mut body) = envelope.request.arguments() else {
            self.telemetry.observation_failed();
            return;
        };
        let error = result.as_ref().err();
        body["method"] = json!(operation.method);
        body["target"] = json!(operation.target);
        body["started_at_ns"] = json!(operation.started_at_ns);
        body["status"] = json!(match error {
            None => "success",
            Some(error) if error.code == ErrorCode::Unknown => "unknown",
            Some(_) => "failure",
        });
        body["result"] = match result {
            Ok(RoomReply::Bool(value)) => Value::Bool(*value),
            _ => Value::Null,
        };
        body["error_code"] = json!(error.map(|error| error.code));
        self.record_management(
            "dst.admin.operation",
            body,
            if error.is_some() { "WARN" } else { "INFO" },
            Some(context),
        );
    }
    pub(crate) fn observe_presence(
        &self,
        shard: &ShardStatus,
        presence: Option<&crate::policy::Presence>,
    ) {
        if let (Some(observer), Some(identity)) =
            (self.telemetry.observer.as_ref(), shard.identity.as_ref())
        {
            observer.observe_presence(&self.cluster_name, &shard.name, identity, presence);
        }
    }

    fn observe_driver(&self, state: &DriverState) {
        if let Some(observer) = self.telemetry.observer.as_ref() {
            observer.observe_state(state, &self.cluster_name);
        }
    }

    fn refresh_shard(&self, state: &DriverState) {
        self.observe_driver(state);
        self.status.send_modify(|status| {
            status.update_shard(state);
        });
    }
    fn interrupt(&self) {
        let _drivers = self.drivers.lock().unwrap();
        self.interrupted
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    fn request_kill(&self, context: &OperationContext) {
        let states = self.driver_states();
        let mut trigger = self.failure_trigger(
            FailureTriggerKind::ForcedStop,
            FailureStage::Shutdown,
            ErrorCode::Unknown,
            true,
            Some(context),
        );
        trigger.operation_id = Some(context.id.clone());
        self.record_failure(trigger, &states, &states.keys().cloned().collect());
        self.restart_required.store(true, Ordering::Release);
        self.interrupt();
        for driver in self.drivers().values() {
            driver.request_kill();
        }
    }

    pub(crate) fn reserve_request(&self) -> Result<OwnedSemaphorePermit> {
        self.requests
            .clone()
            .try_acquire_owned()
            .map_err(|error| match error {
                TryAcquireError::Closed => Error::shutdown(ErrorCode::NotReady),
                TryAcquireError::NoPermits => {
                    Error::new(ErrorCode::Busy, "room request limit reached")
                }
            })
    }

    pub(crate) async fn kill_reserved(
        self: &Arc<Self>,
        slot: OwnedSemaphorePermit,
        parent: &OperationContext,
    ) -> Result<RoomReply> {
        self.invoke_inner(
            Envelope::new(Target::Room, Request::Kill {})?,
            Some(parent),
            Some(PreparedMutation::ReservedKill(slot)),
        )
        .await
    }

    /// A timeout or dropped caller only stops waiting; the accepted mutation remains owned here.
    pub async fn invoke(self: &Arc<Self>, envelope: Envelope) -> Result<RoomReply> {
        self.invoke_inner(envelope, None, None).await
    }

    pub(crate) async fn invoke_in_context(
        self: &Arc<Self>,
        envelope: Envelope,
        context: &OperationContext,
    ) -> Result<RoomReply> {
        self.invoke_inner(envelope, Some(context), None)
            .await
            .map_err(interrupted_by_shutdown)
    }

    pub(crate) async fn regenerate_if_idle(
        self: &Arc<Self>,
        expected_sessions: BTreeMap<String, String>,
        clock: Arc<Mutex<crate::policy::IdleClock>>,
        context: &OperationContext,
    ) -> Result<bool> {
        let request = Request::Regenerate {
            seeds: Default::default(),
            expected_session_id: expected_sessions.get(&self.master()).cloned(),
            require_empty: Some(true),
        };
        let idle = IdleRegeneration {
            expected_sessions,
            clock,
        };
        self.invoke_inner(
            Envelope::new(Target::Room, request)?,
            Some(context),
            Some(PreparedMutation::IdleRegeneration(idle)),
        )
        .await
        .map(|reply| !matches!(reply, RoomReply::Bool(false)))
        .map_err(interrupted_by_shutdown)
    }

    async fn invoke_inner(
        self: &Arc<Self>,
        envelope: Envelope,
        parent: Option<&OperationContext>,
        prepared: Option<PreparedMutation>,
    ) -> Result<RoomReply> {
        envelope.validate()?;
        if let Target::Shard(name) = &envelope.target
            && !self
                .cluster
                .lock()
                .unwrap()
                .shards
                .iter()
                .any(|shard| &shard.name == name)
        {
            return Err(Error::new(ErrorCode::NotFound, "unknown shard"));
        }
        if matches!(envelope.request, Request::Status {}) {
            return self
                .dispatch(&envelope.target, &envelope.request, None, None)
                .await;
        }
        let wait = envelope.timeout()?;
        if !envelope.request.mutating() {
            self.ensure_open()?;
            let _slot = self.reserve_request()?;
            return tokio::select! {
                biased;
                _ = sleep(wait) => Err(Error::new(ErrorCode::Timeout, "query wait timed out")),
                result = self.dispatch(&envelope.target, &envelope.request, None, None) => result,
            };
        }
        let context = OperationContext::child_or(parent, Source::RoomApi, Layer::Room)
            .with_request_players(&envelope.request);
        let operation_id = context.id.clone();
        let worker = self.spawn_mutation(envelope, context, prepared)?;
        // The parent owns the caller's deadline and waits through child cleanup.
        let completed = if parent.is_some() {
            worker.await
        } else {
            timeout(wait, worker).await.map_err(|_| {
                Error::new(
                    ErrorCode::Timeout,
                    "caller wait timed out; the operation is still owned by the room",
                )
                .with_public(PublicError {
                    operation_id: Some(operation_id),
                    ..Default::default()
                })
            })?
        };
        completed.map_err(|_| Error::new(ErrorCode::Internal, "operation worker exited"))?
    }

    fn spawn_mutation(
        self: &Arc<Self>,
        envelope: Envelope,
        context: OperationContext,
        prepared: Option<PreparedMutation>,
    ) -> Result<tokio::task::JoinHandle<Result<RoomReply>>> {
        let duration = envelope.request.completion_timeout()?;
        let interrupted = self.interrupted.subscribe();
        let killing = matches!(envelope.request, Request::Kill {});
        let (slot, permit, idle) = match prepared {
            Some(PreparedMutation::ReservedStop(mut stop)) => {
                let (slot, permit) = stop.handoff(&context)?;
                (slot, Some(permit), None)
            }
            Some(PreparedMutation::ReservedKill(slot)) => (slot, None, None),
            None if killing => (self.reserve_request()?, None, None),
            other => {
                self.ensure_open()?;
                let slot = self.reserve_request()?;
                let permit = self.mutation.clone().try_acquire_owned().map_err(|_| {
                    Error::new(ErrorCode::Busy, "another room mutation is running")
                        .with_details(json!({"operation": self.status().operations.current}))
                })?;
                let _drivers = self.drivers.lock().unwrap();
                self.ensure_open()?;
                if interrupted.has_changed().unwrap_or(true) {
                    return Err(Error::new(
                        ErrorCode::Unknown,
                        "operation interrupted before admission",
                    ));
                }
                if let Some(intent) = StopIntent::for_request(&context.id, &envelope.request) {
                    self.stop_intent.send_replace(Some(intent));
                }
                let idle = match other {
                    Some(PreparedMutation::IdleRegeneration(idle)) => Some(idle),
                    _ => None,
                };
                (slot, Some(permit), idle)
            }
        };
        if killing {
            self.request_kill(&context);
        }
        let room = self.clone();
        Ok(tokio::spawn(async move {
            let permit = match permit {
                Some(permit) => Ok(permit),
                None => room.mutation.clone().acquire_owned().await,
            }
            .map_err(|_| Error::new(ErrorCode::Internal, "room mutation queue closed"))?;
            let result = room
                .run_mutation(envelope, context, interrupted, duration, idle)
                .await;
            drop(permit);
            drop(slot);
            result
        }))
    }

    async fn run_mutation(
        self: &Arc<Self>,
        envelope: Envelope,
        mut context: OperationContext,
        interrupted: watch::Receiver<u64>,
        duration: Duration,
        idle: Option<IdleRegeneration>,
    ) -> Result<RoomReply> {
        let operation = context.status(envelope.request.method(), envelope.target.clone());
        self.status
            .send_modify(|state| state.operations.current = Some(operation.clone()));
        let observation = self.begin_operation(&operation, &mut context, "started");
        let killing = matches!(envelope.request, Request::Kill {});
        let mut result = if !killing && interrupted.has_changed().unwrap_or(true) {
            Err(Error::new(
                ErrorCode::Unknown,
                "operation interrupted before execution",
            ))
        } else if let Request::UpdateMods { restart, .. } = &envelope.request {
            self.update_mods(*restart, interrupted.clone(), &context, duration)
                .await
        } else {
            let dispatch = self.dispatch(
                &envelope.target,
                &envelope.request,
                Some(&context),
                idle.as_ref(),
            );
            let mut cancelled = interrupted.clone();
            tokio::select! {
                result = async {
                    if matches!(envelope.request, Request::Start {}) {
                        dispatch.await
                    } else {
                        timeout(duration, dispatch).await.map_err(|_| Error::new(
                            ErrorCode::Unknown,
                            "operation deadline expired; the world outcome may be unknown",
                        ))?
                    }
                } => result,
                _ = cancelled.changed(), if !killing => Err(Error::new(
                    ErrorCode::Unknown, "operation interrupted by room shutdown",
                )),
            }
        };
        let phase = self.status.borrow().phase;
        let failed_world = phase == Phase::Starting && !interrupted.has_changed().unwrap_or(true);
        // An interrupted start or reload hands cleanup to the stop worker.
        if let Err(error) = &mut result
            && (phase == Phase::Stopping || failed_world)
        {
            if failed_world && !self.requires_container_restart() {
                self.record_operation_failure(error, Some(&context));
            }
            record_cleanup(error, self.stop_inner(false, Some(&context)).await);
            if failed_world {
                self.set_phase(Phase::Failed, Some(error.clone()));
            }
        }
        self.finish_operation(
            &operation,
            &context,
            observation,
            result
                .as_ref()
                .map(|reply| match (&envelope.request, reply) {
                    (Request::Start {}, _) => "ready",
                    (Request::UpdateMods { .. }, _) => mod_download_outcome(&result),
                    (Request::Regenerate { .. }, RoomReply::Bool(false)) => "skipped",
                    _ => "completed",
                }),
        );
        self.record_admin_operation(&operation, &envelope, &result, &context);
        self.status.send_modify(|state| {
            if let Some(mut operation) = state.operations.current.take() {
                operation.complete(&result);
                state.operations.last = Some(operation);
            }
        });
        self.publish_status();
        self.clear_stop_intent(&operation.id);
        result
    }

    pub async fn shutdown_priority(self: &Arc<Self>) -> Result<StopResult> {
        self.shutdown_priority_in_context(None).await
    }

    pub(crate) async fn shutdown_priority_in_context(
        self: &Arc<Self>,
        parent: Option<&OperationContext>,
    ) -> Result<StopResult> {
        self.stop_priority(false, parent).await
    }

    pub(crate) async fn stop_priority(
        self: &Arc<Self>,
        force: bool,
        parent: Option<&OperationContext>,
    ) -> Result<StopResult> {
        {
            let _drivers = self.drivers.lock().unwrap();
            self.shutdown_pending.fetch_add(1, Ordering::AcqRel);
        }
        let mut context = OperationContext::child_or(parent, Source::RoomApi, Layer::Room);
        if force {
            // The current mutation may itself be waiting for a shard to exit.
            self.request_kill(&context);
        } else {
            self.interrupt();
        }
        let permit = self.mutation.clone().try_acquire_owned().ok();
        let room = self.clone();
        tokio::spawn(async move {
            let permit = match permit {
                Some(permit) => Ok(permit),
                None => room.mutation.clone().acquire_owned().await,
            };
            let result = if let Ok(permit) = permit {
                let method = if force { "kill" } else { "stop" };
                let observed = room.start_observed(method, &mut context);
                let result = room.stop_inner(force, Some(&context)).await;
                room.finish_observed(observed, &context, &result);
                drop(permit);
                result
            } else {
                Err(Error::new(
                    ErrorCode::Internal,
                    "room operation queue closed",
                ))
            };
            room.shutdown_pending.fetch_sub(1, Ordering::AcqRel);
            result
        })
        .await
        .map_err(|_| Error::new(ErrorCode::Internal, "priority shutdown worker exited"))?
    }
    pub async fn shutdown(self: &Arc<Self>) -> Result<StopResult> {
        self.invoke(Envelope::new(Target::Room, Request::Stop { notice: None })?)
            .await?
            .into_stopped()
    }
    pub async fn kill(self: &Arc<Self>) -> Result<StopResult> {
        self.invoke(Envelope::new(Target::Room, Request::Kill {})?)
            .await?
            .into_stopped()
    }

    pub(crate) fn launch_topology(&self) -> Result<Cluster> {
        configuration::launch_topology(self.reader())
    }

    async fn start_inner(
        self: &Arc<Self>,
        context: Option<&OperationContext>,
    ) -> Result<RoomReply> {
        self.start_for(Duration::from_secs_f64(START_TIMEOUT), context)
            .await
    }

    pub(crate) async fn start_for(
        self: &Arc<Self>,
        duration: Duration,
        context: Option<&OperationContext>,
    ) -> Result<RoomReply> {
        self.ensure_open()
            .map_err(|_| Error::shutdown(ErrorCode::Unknown))?;
        if self.status().phase == Phase::Running {
            return Ok(RoomReply::Room(Box::new(self.status())));
        }
        self.require_stopped()?;
        self.ensure_launch_allowed()?;
        let cluster = self.launch_topology()?;
        self.drivers.lock().unwrap().clear();
        let attempt_id = self
            .status()
            .operations
            .current
            .map(|operation| operation.id)
            .unwrap_or_else(|| ulid::Ulid::generate().to_string());
        self.with_lock(|lock| {
            recovery::live_start(lock)
                .map_err(configuration::launch_error)
                .map_err(Into::into)
        })?;
        *self.attempt.lock().unwrap() = Some(RunAttempt {
            id: attempt_id,
            startup_complete: false,
            source: context.map(|ctx| ctx.source),
            failure: None,
            observation: Default::default(),
        });
        self.set_phase(Phase::Preparing, None);
        let result = self.prepare_and_start(cluster, duration).await;
        if matches!(result, Ok(StartOutcome::Cancelled)) {
            let mut error = Error::new(ErrorCode::Unknown, "startup interrupted by room shutdown");
            record_cleanup(&mut error, self.stop_inner(false, context).await);
            return Err(error);
        }
        if let Err(mut error) = result {
            self.record_operation_failure(&error, context);
            let cleanup = self.stop_inner(false, context).await;
            record_cleanup(&mut error, cleanup);
            self.set_phase(Phase::Failed, Some(error.clone()));
            return Err(error);
        }
        self.with_lock(recovery::clear_failed_loads)?;
        if let Some(run) = self.attempt.lock().unwrap().as_mut() {
            run.startup_complete = true;
        }
        self.set_phase(Phase::Running, None);
        Ok(RoomReply::Room(Box::new(self.status())))
    }

    async fn prepare_and_start(
        self: &Arc<Self>,
        cluster: Cluster,
        duration: Duration,
    ) -> Result<StartOutcome> {
        self.with_lock(|lock| {
            crate::mods::PreparedMods::prepare(lock, &self.executable, None)?;
            Ok(())
        })?;
        crate::telemetry::validate_context(
            &self.telemetry.local.resource,
            &self.cluster_name,
            cluster.shards.iter().map(|shard| shard.name.as_str()),
        )
        .map_err(Error::requiring_repair)?;
        *self.cluster.lock().unwrap() = cluster.clone();
        self.status.send_modify(|status| {
            status.master = cluster.master().name.clone();
            status.shards = shard_statuses(&cluster, Phase::Starting);
        });
        self.set_phase(Phase::Starting, None);
        let options = &self.options;
        let nonce = self.with_lock(|lock| {
            options.save(lock, cluster.shards.iter().map(|shard| shard.name.as_str()))
        })?;
        for shard in &cluster.shards {
            let mut extra_args = options.extra_args.clone();
            if let Some(port) = self.ports.lock().unwrap().get(&shard.name) {
                extra_args.extend(["-external_port".into(), port.to_string().into()]);
            }
            let mut drivers = self.drivers.lock().unwrap();
            if self.ensure_open().is_err() {
                return Ok(StartOutcome::Cancelled);
            }
            let (mut sender, events) = DriverEvents::channel();
            sender.recorder = self.telemetry.recorder.clone();
            sender.game_logs = self.options.recording.game_logs;
            let driver = Driver::spawn(
                self.reader(),
                &cluster,
                self.shard_executables
                    .get(&shard.name)
                    .unwrap_or(&self.executable),
                &shard.name,
                &nonce,
                extra_args,
                (!self.telemetry.muted).then_some(sender),
            )?;
            drivers.insert(shard.name.clone(), driver.clone());
            self.monitor(shard.name.clone(), &driver, events);
        }
        self.wait_ready(Instant::now() + duration, false)
            .await
            .map(|()| StartOutcome::Ready)
    }

    pub(crate) fn set_generation_installations(
        &mut self,
        executables: BTreeMap<String, PathBuf>,
        capture: bool,
    ) {
        self.shard_executables = executables;
        Arc::get_mut(&mut self.telemetry)
            .expect("unstarted private generation room")
            .muted = true;
        if capture {
            self.options.control = DriverControl::CaptureGeneration;
        }
    }

    async fn stop_inner(
        &self,
        force: bool,
        context: Option<&OperationContext>,
    ) -> Result<StopResult> {
        let before = self.driver_states();
        if force {
            self.restart_required.store(true, Ordering::Release);
            self.record_failure(
                self.failure_trigger(
                    FailureTriggerKind::ForcedStop,
                    FailureStage::Shutdown,
                    ErrorCode::Unknown,
                    true,
                    context,
                ),
                &before,
                &before.keys().cloned().collect(),
            )
        } else {
            self.merge_failure(&before)
        };
        self.set_phase(Phase::Stopping, None);
        let drivers = self.drivers();
        let service = *self.service_shutdown.borrow();
        let stopped = join_all(drivers.into_iter().map(|(name, driver)| {
            let before = &before;
            async move {
                let report = if force {
                    driver.kill().await
                } else if let Some(service) = service {
                    let native = (Instant::now() + Duration::from_secs_f64(STOP_TIMEOUT))
                        .min(service.native);
                    let terminate = (native + Duration::from_secs(10)).min(service.terminate);
                    driver
                        .stop_until(crate::driver::StopDeadlines { native, terminate })
                        .await
                } else {
                    driver.stop(Duration::from_secs_f64(STOP_TIMEOUT)).await
                };
                let after = driver.snapshot();
                let mut result = report.map_err(driver_error).and_then(|report| {
                    if !report.output_drained {
                        return Err(Error::new(
                            ErrorCode::Transport,
                            "game output did not drain",
                        ));
                    }
                    if !force {
                        if let Some(error) = &report.protocol_error {
                            return Err(Error::new(ErrorCode::Protocol, error));
                        }
                        if let Some(error) = after.failure.clone() {
                            return Err(driver_error(error));
                        }
                        if !report.status.success() || report.forced {
                            return Err(Error::new(
                                ErrorCode::Transport,
                                "game process did not exit cleanly",
                            ));
                        }
                    }
                    Ok(ShardStopped::from(&report))
                });
                if let Err(error) = &mut result {
                    self.restart_required.store(true, Ordering::Release);
                    let trigger = self.failure_trigger(
                        FailureTriggerKind::Operation,
                        FailureStage::Shutdown,
                        error.code,
                        force,
                        context,
                    );
                    self.record_failure(trigger, before, &BTreeSet::from([name.clone()]));
                    error.context = ErrorContext::StopShard {
                        stopped: after.exit.clone().map(Box::new),
                        force_requested: force,
                        cause: Box::new(std::mem::take(&mut error.context)),
                    };
                }
                self.refresh_shard(&after);
                ShardResult {
                    shard: name,
                    result: result.into(),
                }
            }
        }))
        .await;
        // Every retained report is final now, including failures from sibling cleanup.
        let persisted = self.finish_failure_after(Some(&before));
        let failure = stopped
            .iter()
            .any(|result| matches!(result.result, Outcome::Failure { .. }));
        let result = StopResult {
            force_requested: force,
            shards: stopped,
        };
        if failure || persisted.is_err() {
            self.restart_required.store(true, Ordering::Release);
            let error = match persisted {
                Err(error) => Error::new(
                    ErrorCode::Internal,
                    format!("failed to persist room cleanup: {error}"),
                ),
                Ok(()) => Error::new(
                    ErrorCode::PartialFailure,
                    "some shard processes did not stop cleanly",
                ),
            }
            .with_context(ErrorContext::Stopped(Box::new(result)));
            self.set_phase(Phase::Failed, Some(error.clone()));
            Err(error)
        } else {
            self.set_phase(Phase::Stopped, None);
            Ok(result)
        }
    }
    fn ready_worlds(&self) -> Result<BTreeMap<String, SessionIdentity>> {
        let status = self.status();
        if status.phase != Phase::Running {
            return Err(Error::new(ErrorCode::NotReady, "room is not running"));
        }
        let mut worlds = BTreeMap::new();
        for mut shard in status.shards {
            let state = self.driver(&shard.name)?.snapshot();
            let identity = shard.observe_readiness(&state);
            shard.readiness.require(&shard.name)?;
            worlds.insert(shard.name, identity?);
        }
        Ok(worlds)
    }
    async fn native(&self, shard: &str, method: &str, args: Value) -> Result<Value> {
        self.native_until(shard, method, args, Instant::now() + COMMAND)
            .await
    }
    async fn native_until(
        &self,
        shard: &str,
        method: &str,
        args: Value,
        deadline: Instant,
    ) -> Result<Value> {
        self.driver(shard)?
            .request_until(method, native_arguments(args), deadline)
            .await
            .map_err(|error| {
                let error = driver_error(error);
                if crate::driver::native_query(method) {
                    shard_check(shard, method, error)
                } else {
                    error
                }
            })
    }
    async fn all(&self, method: &str, args: Value) -> Vec<ShardResult> {
        let names: Vec<_> = self
            .cluster
            .lock()
            .unwrap()
            .shards
            .iter()
            .map(|shard| shard.name.clone())
            .collect();
        join_all(names.into_iter().map(|name| {
            let args = args.clone();
            async move {
                ShardResult {
                    result: self.native(&name, method, args).await.into(),
                    shard: name,
                }
            }
        }))
        .await
    }
    async fn update_mods(
        self: &Arc<Self>,
        restart: bool,
        mut cancelled: watch::Receiver<u64>,
        context: &OperationContext,
        duration: Duration,
    ) -> Result<RoomReply> {
        self.ensure_launch_allowed()?;
        let deadline = Instant::now() + duration;
        tokio::select! {
            result = self.run_stop_notice(&context.id, Some(context)) => result?,
            _ = cancelled.changed() => return Err(Error::shutdown(ErrorCode::Unknown)),
            _ = tokio::time::sleep_until(deadline) => return Err(Error::new(ErrorCode::Unknown,"Mod operation deadline expired before stopping")),
        };
        tokio::time::timeout_at(deadline, self.stop_inner(false, Some(context)))
            .await
            .map_err(|_| {
                Error::new(
                    ErrorCode::Unknown,
                    "Mod operation deadline expired while stopping",
                )
            })??;
        if cancelled.has_changed().unwrap_or(true) {
            return Err(Error::new(
                ErrorCode::Unknown,
                "Mod maintenance interrupted after stopping",
            ));
        }
        self.ensure_launch_allowed()?;
        let proxy = crate::mods::proxy_from_env()?;
        let prepared = self.with_lock(|lock| {
            configuration::launch_topology(lock)?;
            Ok(crate::mods::PreparedMods::prepare(
                lock,
                &self.executable,
                proxy,
            )?)
        })?;
        let (cancel, local_cancelled) = watch::channel(*cancelled.borrow());
        let process = {
            let _drivers = self.drivers.lock().unwrap();
            self.ensure_open()
                .map_err(|_| Error::shutdown(ErrorCode::Unknown))?;
            if cancelled.has_changed().unwrap_or(true) {
                return Err(Error::shutdown(ErrorCode::Unknown));
            }
            if Instant::now() >= deadline {
                return Err(Error::new(
                    ErrorCode::Unknown,
                    "Mod operation deadline expired before download",
                ));
            }
            prepared.spawn_update()?
        };
        let emit = |mut log: LogEvent| {
            log.attributes
                .insert("dst.cluster.name".into(), json!(self.cluster_name));
            log.correlate(context);
            self.telemetry.publish(&log, StreamKind::Logs);
        };
        let update = prepared.finish_update(process, &emit, local_cancelled);
        tokio::pin!(update);
        let result = tokio::select! {
            result = &mut update => result,
            _ = cancelled.changed() => {
                cancel.send_modify(|revision| *revision = revision.wrapping_add(1));
                update.await
            }
            _ = tokio::time::sleep_until(deadline) => {
                cancel.send_modify(|revision| *revision = revision.wrapping_add(1));
                let reason = Error::new(ErrorCode::Unknown, "Mod operation deadline expired during download");
                Err(crate::mods::interruption(reason, update.await))
            }
        }
        .inspect_err(|error| {
            if error.cleanup_failed() {
                self.restart_required.store(true, Ordering::Release);
                self.set_phase(Phase::Failed, Some(error.clone()));
            }
        })?;
        if cancelled.has_changed().unwrap_or(true) {
            return Err(Error::new(
                ErrorCode::Unknown,
                "Mod maintenance interrupted before restarting",
            ));
        }
        if restart {
            self.ensure_open()
                .map_err(|_| Error::shutdown(ErrorCode::Unknown))?;
            tokio::select! {
                started = tokio::time::timeout_at(deadline, self.start_inner(Some(context))) => {
                    started.map_err(|_| Error::new(ErrorCode::Unknown, "Mod operation deadline expired while restarting"))??;
                }
                _ = cancelled.changed() => {
                    return Err(Error::new(ErrorCode::Unknown, "Mod maintenance interrupted while restarting"));
                }
            }
        }
        Ok(RoomReply::Downloaded(result))
    }
    async fn announce(&self, message: &str, count: u64, interval: f64) -> Result<RoomReply> {
        let interval = Duration::from_secs_f64(interval);
        for index in 0..count {
            if index > 0 {
                sleep(interval).await;
            }
            let sent = self
                .native(
                    &self.master(),
                    "announce",
                    json!({"message":message,"count":1}),
                )
                .await?;
            if !native_result::<bool>("announce", sent)? {
                return Ok(RoomReply::Bool(false));
            }
        }
        Ok(RoomReply::Bool(true))
    }

    async fn set_admin(&self, userid: &str, enabled: bool) -> Result<RoomReply> {
        let users = self.with_lock(|lock| crate::permissions::set_admin(lock, userid, enabled))?;
        let shards = self.all("reload_permissions", json!({})).await;
        if !shards.iter().all(|shard| {
            matches!(
                shard.result,
                Outcome::Success {
                    value: Value::Bool(true)
                }
            )
        }) {
            return Err(Error::new(
                ErrorCode::PartialFailure,
                "admin list was updated but some shards did not reload permissions",
            )
            .with_details(json!({"adminlist":users, "shards":shards})));
        }
        Ok(RoomReply::Done)
    }

    async fn dispatch(
        self: &Arc<Self>,
        target: &Target,
        request: &Request,
        context: Option<&OperationContext>,
        idle: Option<&IdleRegeneration>,
    ) -> Result<RoomReply> {
        if let Some(permission) = OfflinePermission::from_request(request)
            && self.require_stopped().is_ok()
        {
            return match permission {
                OfflinePermission::Read(query) => query.read(self.reader()).map_err(file_error),
                OfflinePermission::Edit(edit) => {
                    self.with_lock(|lock| edit.apply(&mut lock.while_stopped()))
                }
            };
        }
        if request.mutating()
            && !matches!(
                request,
                Request::Start {}
                    | Request::Stop { .. }
                    | Request::GentlemanShutdown { .. }
                    | Request::Kill {}
                    | Request::Restart { .. }
                    | Request::UpdateMods { .. }
                    | Request::Configure { .. }
                    | Request::EditConfiguration { .. }
                    | Request::SetPolicy { .. }
            )
        {
            self.ready_worlds()?;
        }
        match request {
            Request::Status {} => {
                let status = self.status();
                if let Target::Shard(name) = target {
                    let shard = status
                        .shards
                        .into_iter()
                        .find(|shard| &shard.name == name)
                        .ok_or_else(|| Error::new(ErrorCode::NotFound, "unknown shard"))?;
                    return Ok(RoomReply::Shard(Box::new(shard)));
                }
                Ok(RoomReply::Room(Box::new(status)))
            }
            Request::Start {} => self.start_inner(context).await,
            Request::Stop { .. } | Request::GentlemanShutdown { .. } => {
                let id = context.map_or("", |context| context.id.as_str());
                self.run_stop_notice(id, context).await?;
                self.stop_inner(false, context)
                    .await
                    .map(RoomReply::Stopped)
            }
            Request::Kill {} => self.stop_inner(true, context).await.map(RoomReply::Stopped),
            Request::Restart { .. } => {
                let id = context.map_or("", |context| context.id.as_str());
                self.run_stop_notice(id, context).await?;
                self.stop_inner(false, context).await?;
                self.start_inner(context).await
            }
            Request::ReadConfiguration {} => Ok(RoomReply::Configuration(Box::new(
                self.read_configuration()?,
            ))),
            Request::ReadPermissions {} => crate::permissions::read(self.reader())
                .map(RoomReply::Permissions)
                .map_err(file_error),
            Request::IsAdmin { userid } => {
                crate::permissions::contains(self.reader(), "adminlist.txt", userid)
                    .map(RoomReply::Bool)
                    .map_err(file_error)
            }
            Request::SetAdmin { userid, enabled } => self.set_admin(userid, *enabled).await,
            Request::Configure {
                configuration,
                replace_permissions,
            } => Ok(RoomReply::Configured {
                changed: self.configure(configuration, *replace_permissions)?,
                policy_changed: false,
            }),
            Request::EditConfiguration { changes, unset } => {
                self.edit_configuration(changes, unset)
            }
            Request::SetPolicy { policy } => self.with_lock(|lock| {
                policy.save(lock)?;
                Ok(RoomReply::Policy(policy.clone()))
            }),
            Request::Save {} => self.save().await,
            Request::SaveMapSnapshot {} => self.save_map_snapshot().await.map(RoomReply::Saved),
            Request::Reset {}
            | Request::Rollback { .. }
            | Request::RollbackToDay { .. }
            | Request::RollbackToSnapshot { .. }
            | Request::Regenerate { .. }
            | Request::RegenerateShard { .. } => self.reload(target, request, idle).await,
            Request::Snapshots { limit, before } => {
                let name = match target {
                    Target::Shard(name) => name.clone(),
                    Target::Room => self.master(),
                };
                self.snapshots(&name, *limit, *before).await
            }
            Request::Execute { .. } => {
                let Target::Shard(name) = target else {
                    unreachable!()
                };
                let result = self.native(name, "evaluate", request.arguments()?).await?;
                console_output(result).map(RoomReply::Text)
            }
            Request::ExecuteAll { .. } => {
                shard_results(self.all("evaluate", request.arguments()?).await, |value| {
                    console_output(value).map(Value::String)
                })
            }
            Request::ConnectedShards {} => {
                let Target::Shard(name) = target else {
                    unreachable!()
                };
                self.native(name, "connected_shards", json!({"current_name":name}))
                    .await
                    .map(RoomReply::Native)
            }
            Request::GetPlayer { .. }
            | Request::Inventory { .. }
            | Request::SetVitals { .. }
            | Request::KillPlayer { .. }
            | Request::Revive { .. }
            | Request::Despawn { .. }
            | Request::Migrate { .. }
            | Request::Teleport { .. }
            | Request::Give { .. }
            | Request::Remove { .. } => self.player_request(target, request).await,
            Request::Kick { userid } => self.kick(userid).await,
            Request::VoteCommands {}
            | Request::GetVote {}
            | Request::StartVote { .. }
            | Request::CancelVote {} => {
                let master = self.master();
                let mut args = request.arguments()?;
                if let Request::StartVote { starter_userid, .. } = request {
                    self.check_remote_vote_access(&master, starter_userid, &mut args)
                        .await?;
                }
                let vote = vote_result(self.native(&master, request.method(), args).await?)?;
                if matches!(request, Request::CancelVote {}) {
                    native_result(request.method(), vote).map(RoomReply::Bool)
                } else {
                    Ok(RoomReply::Native(vote))
                }
            }
            Request::Announce {
                message,
                count,
                interval,
            } => self.announce(message, *count, *interval).await,
            Request::Ban { .. }
            | Request::Unban { .. }
            | Request::Blocklist { .. }
            | Request::IsBlocked { .. }
            | Request::IsWhitelisted { .. }
            | Request::Whitelist { .. }
            | Request::Unwhitelist { .. } => {
                let value = self
                    .native(&self.master(), request.method(), request.arguments()?)
                    .await?;
                match request {
                    Request::Blocklist {} => {
                        native_result(request.method(), value).map(RoomReply::Users)
                    }
                    Request::IsBlocked { .. } | Request::IsWhitelisted { .. } => {
                        native_result(request.method(), value).map(RoomReply::Bool)
                    }
                    _ => native_result(request.method(), value).map(|()| RoomReply::Done),
                }
            }
            Request::UpdateMods { .. } => {
                unreachable!("Mod updates are owned by the retained room worker")
            }

            Request::Pause { .. } => match target {
                Target::Shard(name) => {
                    let value = self
                        .native(name, request.method(), request.arguments()?)
                        .await?;
                    native_result(request.method(), value).map(RoomReply::Bool)
                }
                Target::Room => shard_results(
                    self.all(request.method(), request.arguments()?).await,
                    |value| native_result(request.method(), value).map(Value::Bool),
                ),
            },
            Request::ExecuteJson { .. }
            | Request::Evaluate { .. }
            | Request::Health {}
            | Request::Presence {}
            | Request::Room {}
            | Request::World {}
            | Request::Runtime {}
            | Request::Mods {}
            | Request::ListPlayers {} => match target {
                Target::Shard(name) => self
                    .native(name, request.method(), request.arguments()?)
                    .await
                    .map(RoomReply::Native),
                Target::Room => {
                    shard_results(self.all(request.method(), request.arguments()?).await, Ok)
                }
            },
        }
    }
}

impl RoomStatus {
    fn update_shard(&mut self, state: &DriverState) -> Option<&mut ShardStatus> {
        let shard = self
            .shards
            .iter_mut()
            .find(|shard| shard.name == state.shard)?;
        shard.pid = state.running.then_some(state.pid);
        shard.identity = shard.observe_readiness(state).ok();
        shard.error = state
            .failure
            .as_ref()
            .map(|failure| driver_error(failure.clone()));
        if !state.running {
            shard.phase = if state.failure.is_some() {
                Phase::Failed
            } else {
                Phase::Stopped
            };
        }
        Some(shard)
    }
}

impl ShardStatus {
    fn observe_readiness(&mut self, state: &DriverState) -> Result<SessionIdentity> {
        let current = identity(state);
        if self.identity.as_ref() != current.as_ref().ok() {
            self.readiness.missing_shards = vec![self.name.clone()];
        }
        self.readiness.process_running = state.running;
        self.readiness.world_loaded =
            state.running && state.native_ready && state.session_id.is_some();
        self.readiness.control_ready = state.ready;
        current
    }
}

fn identity(state: &DriverState) -> Result<SessionIdentity> {
    Ok(SessionIdentity {
        session_id: state.session_id.clone().ok_or_else(|| {
            Error::new(ErrorCode::NotReady, "native world session is unavailable")
        })?,
        process_id: state.process_id.clone(),
        generation: state
            .generation
            .ok_or_else(|| Error::new(ErrorCode::NotReady, "Lua generation is unavailable"))?,
    })
}
fn shard_statuses(cluster: &Cluster, phase: Phase) -> Vec<ShardStatus> {
    cluster
        .shards
        .iter()
        .map(|shard| ShardStatus {
            name: shard.name.clone(),
            is_master: shard.master,
            phase,
            pid: None,
            identity: None,
            readiness: Readiness::default(),
            error: None,
        })
        .collect()
}

fn native_result<T: serde::de::DeserializeOwned>(method: &str, value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| {
        Error::new(
            ErrorCode::Protocol,
            format!("invalid native {method} result"),
        )
    })
}

fn shard_results(
    mut shards: Vec<ShardResult>,
    decode: impl Fn(Value) -> Result<Value>,
) -> Result<RoomReply> {
    for shard in &mut shards {
        if let Outcome::Success { value } = &mut shard.result {
            shard.result = decode(value.take()).into();
        }
    }
    if shards
        .iter()
        .any(|shard| matches!(shard.result, Outcome::Failure { .. }))
    {
        return Err(Error::new(
            ErrorCode::PartialFailure,
            "one or more shard requests failed",
        )
        .with_details(json!({"shards": shards})));
    }
    Ok(RoomReply::Shards(shards))
}

fn console_output(mut evaluated: Value) -> Result<String> {
    if !evaluated["error"].is_null() {
        let message = evaluated["error"]["message"]
            .as_str()
            .unwrap_or("Lua evaluation failed");
        return Err(Error::new(ErrorCode::Lua, message).with_details(evaluated));
    }
    let Some(Value::String(output)) = evaluated.get_mut("output") else {
        return Err(Error::new(
            ErrorCode::Protocol,
            "Lua evaluation returned no console output",
        ));
    };
    Ok(std::mem::take(output))
}

fn vote_result(result: Value) -> Result<Value> {
    if let Some(error) = result.get("error") {
        return Err(Error::deserialize(error).map_err(Error::internal)?);
    }
    Ok(result)
}

fn native_arguments(mut arguments: Value) -> Value {
    // Lua treats JSON null as a value, while omitted optional arguments are nil.
    if let Some(arguments) = arguments.as_object_mut() {
        arguments.retain(|_, value| !value.is_null());
    }
    arguments
}
pub(crate) fn file_error(error: anyhow::Error) -> Error {
    error.downcast::<Error>().unwrap_or_else(Error::internal)
}
fn driver_error(error: DriverError) -> Error {
    let code = match error.code {
        DriverErrorCode::InvalidRequest => ErrorCode::Invalid,
        DriverErrorCode::NotReady => ErrorCode::NotReady,
        DriverErrorCode::Busy => ErrorCode::Busy,
        DriverErrorCode::Unsupported => ErrorCode::Unsupported,
        DriverErrorCode::NotFound => ErrorCode::NotFound,
        DriverErrorCode::StaleReference => ErrorCode::StaleReference,
        DriverErrorCode::Lua => ErrorCode::Lua,
        DriverErrorCode::Unknown => ErrorCode::Unknown,
        DriverErrorCode::Timeout => ErrorCode::Timeout,
        DriverErrorCode::Transport => ErrorCode::Transport,
        DriverErrorCode::Protocol => ErrorCode::Protocol,
    };
    Error::new(code, error.message.clone()).with_context(ErrorContext::Driver(Box::new(error)))
}

fn shard_check(shard: &str, command: &str, mut error: Error) -> Error {
    error.context = ErrorContext::Check {
        command: command.into(),
        shards: BTreeSet::from([shard.into()]),
        cause: Box::new(error.context),
    };
    error
}

fn unconfirmed(command: &str, shard: &str, cause: Error, dispatch: Option<Error>) -> Error {
    Error::new(
        ErrorCode::Unknown,
        format!("cannot confirm {command}: {cause}"),
    )
    .with_context(ErrorContext::Unconfirmed {
        command: command.into(),
        shard: shard.into(),
        cause: Box::new(cause),
        dispatch: dispatch.map(Box::new),
    })
}

fn record_cleanup(error: &mut Error, cleanup: Result<StopResult>) {
    error.context = ErrorContext::Cleanup {
        cause: Box::new(std::mem::take(&mut error.context)),
        cleanup: Box::new(Outcome::from(cleanup)),
    };
}

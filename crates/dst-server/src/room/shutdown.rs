//! One in-flight stop intent and the service's shared shutdown deadlines.

use super::*;
use crate::driver::StopDeadlines;

#[derive(Clone, Copy)]
pub(crate) struct ShutdownDeadlines {
    pub handoff: Instant,
    pub notice: Instant,
    pub native: Instant,
    pub terminate: Instant,
}

pub(crate) struct StopReservation {
    resources: Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)>,
    room: Arc<Room>,
    id: String,
    pub(super) interrupted: watch::Receiver<u64>,
    pub(super) revision: u64,
}

impl Drop for StopReservation {
    fn drop(&mut self) {
        if self.resources.is_some() {
            self.room.clear_stop_intent(&self.id);
        }
    }
}

impl StopReservation {
    pub(crate) async fn stop(
        self,
        request: Request,
        parent: &OperationContext,
    ) -> Result<RoomReply> {
        let room = self.room.clone();
        room.invoke_inner(
            Envelope::new(Target::Room, request)?,
            Some(parent),
            Some(PreparedMutation::ReservedStop(self)),
        )
        .await
        .map_err(interrupted_by_shutdown)
    }

    pub(super) fn handoff(
        &mut self,
        child: &OperationContext,
    ) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
        let _drivers = self.room.drivers.lock().unwrap();
        self.room.ensure_open()?;
        if child.parent_id.as_deref() != Some(self.id.as_str())
            || *self.interrupted.borrow() != self.revision
        {
            return Err(Error::new(
                ErrorCode::Unknown,
                "reserved stop interrupted before admission",
            ));
        }
        if !self.room.stop_intent.send_if_modified(|intent| {
            if let Some(intent) = intent.as_mut().filter(|intent| intent.id == self.id) {
                intent.id.clone_from(&child.id);
                true
            } else {
                false
            }
        }) {
            return Err(Error::new(
                ErrorCode::Unknown,
                "reserved stop no longer owns its intent",
            ));
        }
        self.resources.take().ok_or_else(|| {
            Error::new(
                ErrorCode::Internal,
                "stop reservation was already handed off",
            )
        })
    }
}

impl ShutdownDeadlines {
    pub(crate) fn new(start: Instant) -> Self {
        Self {
            handoff: start + Duration::from_secs(180),
            notice: start + Duration::from_secs(250),
            native: start + Duration::from_secs(370),
            terminate: start + Duration::from_secs(380),
        }
    }

    fn stop(self) -> StopDeadlines {
        StopDeadlines {
            native: self.native,
            terminate: self.terminate,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum NoticeOutcome {
    Planned,
    Sending,
    Accepted,
    Rejected,
    Error,
    Unknown,
}

#[derive(Clone)]
pub(crate) struct StopIntent {
    id: String,
    notice: Option<Countdown>,
    gentleman: bool,
    deadline: Option<Instant>,
    next: Option<Instant>,
    outcome: NoticeOutcome,
}

impl StopIntent {
    pub(super) fn new(id: &str, notice: Option<Countdown>) -> Self {
        Self {
            id: id.into(),
            notice,
            gentleman: false,
            deadline: None,
            next: Some(Instant::now()),
            outcome: NoticeOutcome::Planned,
        }
    }

    pub(crate) fn for_request(id: &str, request: &Request) -> Option<Self> {
        match request {
            Request::Stop { notice }
            | Request::Restart { notice }
            | Request::UpdateMods { notice, .. } => Some(Self::new(id, notice.clone())),
            _ => request.gentleman_notice().map(|notice| Self {
                gentleman: true,
                ..Self::new(id, Some(notice))
            }),
        }
    }

    fn shorten_notice(&mut self, at: Instant) {
        if self.notice.is_some() {
            self.deadline = Some(self.deadline.map_or(at, |deadline| deadline.min(at)));
            self.next = self.next.map(|next| next.min(at));
        }
    }

    fn next_notice(&self, notice: &Countdown, deadline: Instant, now: Instant) -> Instant {
        let remaining = deadline.saturating_duration_since(now);
        let interval = Duration::from_secs_f64(notice.interval);
        if !self.gentleman {
            return crate::policy::next_notice(deadline, remaining, interval);
        }
        // Shortening the deadline must not shift the cadence set by the first confirmation.
        let elapsed = match self.next {
            Some(at) if self.outcome != NoticeOutcome::Planned => now.saturating_duration_since(at),
            _ => Duration::ZERO,
        };
        let offset = Duration::from_nanos_u128(elapsed.as_nanos() % interval.as_nanos());
        now + (interval - offset).min(remaining)
    }
}

impl Room {
    pub(crate) fn reserve_stop(self: &Arc<Self>, intent: StopIntent) -> Result<StopReservation> {
        let _drivers = self.drivers.lock().unwrap();
        self.ensure_open()?;
        let slot = self.reserve_request()?;
        let mutation = self.mutation.clone().try_acquire_owned().map_err(|_| {
            Error::new(ErrorCode::Busy, "another room mutation is running")
                .with_details(json!({"operation":self.status().operations.current}))
        })?;
        let interrupted = self.interrupted.subscribe();
        let revision = *interrupted.borrow();
        let id = intent.id.clone();
        self.stop_intent.send_replace(Some(intent));
        Ok(StopReservation {
            resources: Some((slot, mutation)),
            room: self.clone(),
            id,
            interrupted,
            revision,
        })
    }

    pub(super) fn ensure_open(&self) -> Result<()> {
        if self.shutdown_pending.load(Ordering::Acquire) > 0 {
            Err(Error::shutdown(ErrorCode::NotReady))
        } else {
            Ok(())
        }
    }

    pub(crate) fn finish_stop_notice(&self) -> bool {
        self.stop_intent.send_if_modified(|intent| {
            let Some(intent) = intent else { return false };
            intent.shorten_notice(Instant::now());
            true
        })
    }

    pub(super) fn clear_stop_intent(&self, id: &str) {
        let _drivers = self.drivers.lock().unwrap();
        if self.service_shutdown.borrow().is_none() {
            self.stop_intent
                .send_if_modified(|intent| intent.take_if(|stop| stop.id == id).is_some());
        }
    }

    pub(crate) fn begin_service_shutdown(&self, deadlines: ShutdownDeadlines) {
        let drivers = self.drivers.lock().unwrap();
        self.shutdown_pending.fetch_add(1, Ordering::AcqRel);
        self.service_shutdown.send_replace(Some(deadlines));
        for driver in drivers.values() {
            driver.tighten_stop(deadlines.stop());
        }
        self.stop_intent.send_modify(|intent| {
            if let Some(intent) = intent.as_mut() {
                intent.deadline = intent
                    .deadline
                    .map(|at| at.min(deadlines.notice - NOTICE_SEND_TIMEOUT));
                intent.next = intent
                    .next
                    .map(|at| at.min(deadlines.notice - NOTICE_SEND_TIMEOUT));
            }
        });
    }

    pub(crate) fn set_service_stop_plan(
        &self,
        plan: Option<(Countdown, Instant)>,
        context: &OperationContext,
    ) {
        if let Some((notice, at)) = plan {
            self.stop_intent.send_modify(|intent| {
                let current =
                    intent.get_or_insert_with(|| StopIntent::new(&context.id, Some(notice)));
                current.shorten_notice(at);
            });
        }
    }

    pub(crate) fn expedite_service_shutdown(
        &self,
        reason: &str,
        context: &OperationContext,
    ) -> bool {
        if !self.shutdown_expedited.swap(true, Ordering::AcqRel) {
            self.record_management(
                "dst.server.shutdown",
                json!({"stage":"handoff","reason":reason}),
                "WARN",
                Some(context),
            );
            self.interrupt();
            return true;
        }
        false
    }

    pub(crate) async fn enforce_service_deadlines(
        &self,
        deadlines: ShutdownDeadlines,
        context: &OperationContext,
    ) {
        tokio::time::sleep_until(deadlines.native).await;
        for driver in self.drivers().values() {
            if !driver.snapshot().running {
                continue;
            }
            self.record_management("dst.server.shutdown", json!({"stage":"terminate","reason":"native_deadline","shard":driver.snapshot().shard}), "WARN", Some(context));
            driver.tighten_stop(deadlines.stop());
            driver.request_shutdown(deadlines.terminate);
        }
        tokio::time::sleep_until(deadlines.terminate).await;
        for driver in self.drivers().values() {
            if !driver.snapshot().running {
                continue;
            }
            self.record_management("dst.server.shutdown", json!({"stage":"kill","reason":"terminate_deadline","shard":driver.snapshot().shard}), "WARN", Some(context));
            driver.request_kill();
        }
    }

    pub(crate) async fn shutdown_service(
        self: &Arc<Self>,
        deadlines: ShutdownDeadlines,
        parent: &OperationContext,
    ) -> Result<StopResult> {
        let mut interrupted = self.interrupted.subscribe();
        let permit = self.mutation.clone().acquire_owned();
        tokio::pin!(permit);
        let permit = match tokio::time::timeout_at(deadlines.handoff, &mut permit).await {
            Ok(result) => result,
            Err(_) => {
                self.expedite_service_shutdown("handoff_timeout", parent);
                permit.await
            }
        }
        .map_err(|_| Error::new(ErrorCode::Internal, "room operation queue closed"))?;
        let mut context = parent.child(Layer::Room);
        let operation = context.status("stop", Target::Room);
        let observation = self.begin_operation(&operation, &mut context, "started");
        if self.shutdown_expedited.load(Ordering::Acquire) || Instant::now() >= deadlines.handoff {
            self.notice_skipped("handoff_ended", Some(&context));
        } else if self.requires_container_restart() {
            self.notice_skipped("fault", Some(&context));
        } else if self.status().phase != Phase::Running {
            self.notice_skipped("no_running_world", Some(&context));
        } else {
            self.stop_intent.send_if_modified(|intent| {
                if intent.is_none() {
                    *intent = Some(StopIntent::new(&context.id, shutdown_notice()));
                    true
                } else {
                    false
                }
            });
            let id = self
                .stop_intent
                .borrow()
                .as_ref()
                .expect("service stop intent")
                .id
                .clone();
            if id != context.id {
                self.record_management(
                    "dst.server.shutdown_notice",
                    json!({"stage":"continued","stop_intent_id":id}),
                    "INFO",
                    Some(&context),
                );
            }
            tokio::select! {
                biased;
                _ = interrupted.changed() => self.notice_skipped("interrupted", Some(&context)),
                result = self.run_stop_notice(&id, Some(&context)) => {
                    if result.is_err() {
                        self.notice_skipped("service_shutdown", Some(&context));
                    }
                },
            }
        }
        let result = self.stop_inner(false, Some(&context)).await;
        self.finish_operation(
            &operation,
            &context,
            observation,
            result.as_ref().map(|_| "completed"),
        );
        drop(permit);
        result
    }

    pub(super) fn notice_skipped(&self, reason: &str, context: Option<&OperationContext>) {
        self.record_management(
            "dst.server.shutdown_notice",
            json!({"stage":"skipped","reason":reason}),
            "INFO",
            context,
        );
    }

    pub(crate) async fn stop_announcement(&self, message: String, context: &OperationContext) {
        let _ = self
            .send_stop_notice(message, "final", Some(context), NOTICE_SEND_TIMEOUT)
            .await;
    }

    async fn send_stop_notice(
        &self,
        message: String,
        stage: &str,
        context: Option<&OperationContext>,
        duration: Duration,
    ) -> NoticeOutcome {
        if duration.is_zero() {
            self.notice_skipped("deadline", context);
            return NoticeOutcome::Unknown;
        }
        let result = match self.driver(&self.master()) {
            Ok(driver) => driver
                .request("announce", json!({"message":message,"count":1}), duration)
                .await
                .map_err(driver_error),
            Err(error) => Err(error),
        };
        let outcome = match &result {
            Ok(value) if *value == true => NoticeOutcome::Accepted,
            Ok(_) => NoticeOutcome::Rejected,
            Err(error) if matches!(error.code, ErrorCode::Timeout | ErrorCode::Unknown) => {
                NoticeOutcome::Unknown
            }
            Err(_) => NoticeOutcome::Error,
        };
        let error = result.as_ref().err();
        let driver = error.and_then(Error::driver);
        self.record_management(
            "dst.server.shutdown_notice",
            json!({
                "stage":stage,
                "outcome":outcome,
                "error_code":error.map(|error|error.code),
                "written":driver.map(|error|error.written),
                "accepted":driver.map(|error|error.accepted),
            }),
            if outcome == NoticeOutcome::Accepted {
                "INFO"
            } else {
                "WARN"
            },
            context,
        );
        outcome
    }

    pub(super) async fn run_stop_notice(
        &self,
        id: &str,
        context: Option<&OperationContext>,
    ) -> Result<()> {
        if self
            .drivers()
            .values()
            .all(|driver| !driver.snapshot().running)
        {
            self.notice_skipped("no_running_world", context);
            return Ok(());
        }
        let mut changes = self.stop_intent.subscribe();
        let check_occupancy = changes.borrow().as_ref().is_some_and(|intent| {
            intent.id == id && intent.gentleman && intent.outcome == NoticeOutcome::Planned
        });
        if check_occupancy && !self.occupied().await? {
            self.notice_skipped("empty", context);
            return Ok(());
        }
        if !self
            .driver(&self.master())
            .is_ok_and(|driver| driver.snapshot().ready)
        {
            self.notice_skipped("master_unavailable", context);
            if check_occupancy {
                return Err(Error::new(ErrorCode::NotReady, "cannot announce shutdown"));
            }
            return Ok(());
        }
        loop {
            let Some(intent) = changes
                .borrow_and_update()
                .as_ref()
                .filter(|intent| intent.id == id)
                .cloned()
            else {
                return Ok(());
            };
            let Some(ref notice) = intent.notice else {
                self.notice_skipped("explicit_none", context);
                return Ok(());
            };
            if intent.outcome == NoticeOutcome::Sending && intent.next.is_none() {
                self.notice_skipped("prior_result_unknown", context);
                return Ok(());
            }
            let Some(next) = intent.next else {
                return Ok(());
            };
            tokio::select! {
                biased;
                _ = changes.changed() => continue,
                _ = tokio::time::sleep_until(next) => {},
            }
            let now = Instant::now();
            let first = intent.outcome == NoticeOutcome::Planned;
            let mut remaining = intent
                .deadline
                .map_or(Duration::from_secs_f64(notice.delay), |at| {
                    at.saturating_duration_since(now)
                });
            if first {
                remaining = remaining.min(Duration::from_secs_f64(notice.delay));
            } else if intent.gentleman && remaining.is_zero() {
                return Ok(());
            }
            let stage = if first {
                "first"
            } else if remaining.is_zero() {
                "final"
            } else {
                "reminder"
            };
            let cap = self
                .service_shutdown
                .borrow()
                .map(|deadlines| deadlines.notice);
            let mut duration = cap.map_or(NOTICE_SEND_TIMEOUT, |at| {
                NOTICE_SEND_TIMEOUT.min(at.saturating_duration_since(now))
            });
            if intent.deadline.is_some() && !remaining.is_zero() {
                duration = duration.min(remaining);
            }
            let message = crate::policy::render_countdown(notice, remaining.as_secs_f64())
                .map_err(|error| Error::internal(error.to_string()))?;
            self.stop_intent.send_modify(|current| {
                let Some(current) = current.as_mut().filter(|intent| intent.id == id) else {
                    return;
                };
                current.outcome = NoticeOutcome::Sending;
                current.next = intent
                    .deadline
                    .filter(|_| !first && !remaining.is_zero())
                    .map(|at| intent.next_notice(notice, at, now));
            });
            let outcome = self
                .send_stop_notice(message, stage, context, duration)
                .await;
            let cap = self
                .service_shutdown
                .borrow()
                .map(|deadlines| deadlines.notice);
            self.stop_intent.send_modify(|current| {
                let Some(current) = current.as_mut().filter(|intent| intent.id == id) else {
                    return;
                };
                current.outcome = outcome;
                let now = Instant::now();
                if first {
                    if outcome != NoticeOutcome::Accepted || remaining.is_zero() {
                        current.next = None;
                        return;
                    }
                    let at = now + Duration::from_secs_f64(notice.delay);
                    let at = current.deadline.map_or(at, |deadline| deadline.min(at));
                    current.deadline =
                        Some(cap.map_or(at, |cap| at.min(cap - NOTICE_SEND_TIMEOUT)));
                } else if remaining.is_zero() {
                    current.next = None;
                    return;
                }
                let at = current
                    .deadline
                    .expect("accepted or existing notice has a deadline");
                current.next = Some(intent.next_notice(notice, at, now));
            });
            if intent.gentleman && first && outcome != NoticeOutcome::Accepted {
                return Err(Error::new(
                    ErrorCode::NotReady,
                    "shutdown announcement was not confirmed",
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests;

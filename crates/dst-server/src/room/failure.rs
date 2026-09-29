use super::*;

pub(super) struct RunAttempt {
    pub(super) id: String,
    pub(super) startup_complete: bool,
    pub(super) failure: Option<recovery::FailureRecord>,
    pub(super) observation: recovery::FailureObservation,
    pub(super) source: Option<Source>,
}

impl Room {
    fn failure_stage(&self, phase: Phase) -> FailureStage {
        let attempt = self.attempt.lock().unwrap();
        match phase {
            Phase::Preparing => FailureStage::Prepare,
            // A reload also uses Starting while it waits for the new worlds.
            Phase::Starting if attempt.as_ref().is_none_or(|run| !run.startup_complete) => {
                FailureStage::Startup
            }
            _ => FailureStage::Runtime,
        }
    }

    pub(super) fn failure_trigger(
        &self,
        kind: FailureTriggerKind,
        stage: FailureStage,
        code: ErrorCode,
        force_requested: bool,
        context: Option<&OperationContext>,
    ) -> FailureTrigger {
        FailureTrigger {
            kind,
            stage,
            code: Some(code),
            command: None,
            force_requested,
            operation_id: self
                .status()
                .operations
                .current
                .map(|operation| operation.id)
                .or_else(|| context.map(|context| context.id.clone())),
            observed_at_ms: timestamp() / 1_000_000,
        }
    }

    pub(super) fn record_failure(
        &self,
        trigger: FailureTrigger,
        states: &BTreeMap<String, DriverState>,
        failed: &BTreeSet<String>,
    ) {
        let required = self
            .cluster
            .lock()
            .unwrap()
            .shards
            .iter()
            .map(|shard| shard.name.clone())
            .collect();
        let mut attempt = self.attempt.lock().unwrap();
        let Some(attempt) = attempt.as_mut() else {
            return;
        };
        if let Some(record) = &mut attempt.failure {
            record.trigger.force_requested |= trigger.force_requested;
            if !record.complete {
                record.merge_observed(states);
            }
        } else {
            attempt.failure = Some(recovery::FailureRecord::capture(
                attempt.id.clone(),
                trigger,
                &required,
                states,
                failed,
            ));
        }
    }

    pub(super) fn merge_failure(&self, states: &BTreeMap<String, DriverState>) {
        if let Some(record) = self
            .attempt
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|run| run.failure.as_mut())
            && !record.complete
        {
            record.merge_observed(states);
        }
    }

    pub fn last_failure(&self) -> Option<recovery::FailureRecord> {
        self.attempt.lock().unwrap().as_ref()?.failure.clone()
    }

    pub(crate) fn finish_failure(&self) -> Result<()> {
        self.finish_failure_after(None)
    }

    pub(super) fn finish_failure_after(
        &self,
        before: Option<&BTreeMap<String, DriverState>>,
    ) -> Result<()> {
        let states = self.driver_states();
        let mut current = self.attempt.lock().unwrap();
        let Some(run) = current.as_mut() else {
            return Ok(());
        };
        let Some(record) = run.failure.as_mut() else {
            *current = None;
            return Ok(());
        };
        if !record.complete {
            if let Some(before) = before {
                record.merge_observed(before);
            }
            record.finish(&states);
            self.record_management(
                "dst.recovery.transition",
                json!({"stage":"failure_finalized","source":run.source,"failure":record}),
                "ERROR",
                None,
            );
        }
        self.with_lock(|lock| run.observation.persist(lock, &record.classification))
    }

    pub(super) fn record_operation_failure(
        &self,
        error: &Error,
        context: Option<&OperationContext>,
    ) {
        self.restart_required.store(true, Ordering::Release);
        let states = self.driver_states();
        let phase = self.status.borrow().phase;
        let mut trigger = self.failure_trigger(
            FailureTriggerKind::Operation,
            self.failure_stage(phase),
            error.code,
            false,
            context,
        );
        trigger.command = error.command().map(str::to_owned);
        self.record_failure(trigger, &states, &error.failed_shards());
    }

    pub async fn force_fault(self: &Arc<Self>, error: Error) -> Result<StopResult> {
        self.force_fault_in_context(error, None).await
    }

    pub(crate) async fn force_fault_in_context(
        self: &Arc<Self>,
        error: Error,
        parent: Option<&OperationContext>,
    ) -> Result<StopResult> {
        let context = OperationContext::child_or(parent, Source::RoomApi, Layer::Room);
        self.record_operation_failure(&error, Some(&context));
        self.start_fault_cleanup(error, context);
        self.wait_fault_cleanup()
            .await?
            .ok_or_else(|| Error::new(ErrorCode::Internal, "fault cleanup was not started"))
    }

    pub(super) fn start_fault_cleanup(
        self: &Arc<Self>,
        error: Error,
        mut context: OperationContext,
    ) {
        let mut current = self.fault_cleanup.lock().unwrap();
        if current.is_some() {
            return;
        }
        let (complete, completion) = watch::channel(None);
        *current = Some(completion);
        self.interrupt();
        let room = self.clone();
        tokio::spawn(async move {
            let permit = room.mutation.clone().acquire_owned().await;
            let observed = room.start_observed("fault_cleanup", &mut context);
            let result = if permit.is_ok() {
                room.stop_inner(false, Some(&context)).await
            } else {
                Err(Error::new(
                    ErrorCode::Internal,
                    "room operation queue closed",
                ))
            };
            room.set_phase(Phase::Failed, Some(error));
            room.finish_observed(observed, &context, &result);
            drop(permit);
            complete.send_replace(Some(result));
        });
    }

    pub(crate) async fn wait_fault_cleanup(&self) -> Result<Option<StopResult>> {
        let completion = self.fault_cleanup.lock().unwrap().clone();
        let Some(mut completion) = completion else {
            return Ok(None);
        };
        completion
            .wait_for(Option::is_some)
            .await
            .map_err(|_| Error::new(ErrorCode::Internal, "fault cleanup worker exited"))?
            .clone()
            .expect("completed fault cleanup")
            .map(Some)
    }

    pub(crate) fn missing_world_file(&self, state: &DriverState) -> Option<Error> {
        let crate::driver::LoadFailure::Missing { session_id, .. } =
            state.current_load_failure()?
        else {
            return None;
        };
        let path = self.directory.join(&state.shard).join("save/session");
        Some(Error::configuration(
            "session",
            format!(
                "missing world file for {} session {session_id} in {}",
                state.shard,
                path.display()
            ),
        ))
    }

    pub(super) fn observe_monitored_shard(self: &Arc<Self>, driver: &Driver, state: &DriverState) {
        if self
            .drivers
            .lock()
            .unwrap()
            .get(&state.shard)
            .is_none_or(|current| !current.same_process(driver))
        {
            return;
        }
        self.refresh_shard(state);
        let phase = self.status.borrow().phase;
        if !matches!(phase, Phase::Starting | Phase::Running) {
            return;
        }
        let load = recovery::verified_load_failure(state);
        let missing = self.missing_world_file(state);
        let load_error = load.is_some() || missing.is_some();
        if state.running && !load_error {
            return;
        }
        let error = if let Some(file) = load {
            Error::new(ErrorCode::Lua, "native world decode failed")
                .with_details(json!({"shard":state.shard,"file":file}))
        } else if let Some(error) = missing {
            error
        } else {
            Error::new(
                ErrorCode::Transport,
                state.failure.as_ref().map_or_else(
                    || "configured shard exited unexpectedly".into(),
                    |error| error.message.clone(),
                ),
            )
            .with_details(json!({"shard":state.shard}))
        };
        self.restart_required.store(true, Ordering::Release);
        let mut trigger = self.failure_trigger(
            if load_error {
                FailureTriggerKind::Operation
            } else {
                FailureTriggerKind::ProcessExited
            },
            self.failure_stage(phase),
            error.code,
            false,
            None,
        );
        if load_error {
            trigger.command = Some("load_world".into());
        }
        self.record_failure(
            trigger,
            &self.driver_states(),
            &BTreeSet::from([state.shard.clone()]),
        );
        self.set_phase(Phase::Failed, Some(error.clone()));
        if state.running {
            driver.request_shutdown(Instant::now() + Duration::from_secs(10));
        }
        self.start_fault_cleanup(
            error,
            OperationContext::new(Source::Recovery, Layer::Room, None),
        );
    }
}

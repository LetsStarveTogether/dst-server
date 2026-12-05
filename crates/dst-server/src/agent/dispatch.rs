use super::*;

impl Controller {
    pub(super) async fn invoke(self: &Arc<Self>, envelope: Envelope) -> model::Result<Value> {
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
            self.bump_interrupted();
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
                .all(|pointer| crate::rooms::pointer_within(pointer, "/policy")),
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
                } else if self.schedule_open()?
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
}

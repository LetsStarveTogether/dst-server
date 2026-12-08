use super::*;
use std::path::Path;

impl Controller {
    fn status_response(&self) -> model::Result<RoomReply> {
        Ok(RoomReply::Game(Box::new(self.status()?)))
    }

    pub(super) async fn invoke(self: &Arc<Self>, envelope: Envelope) -> model::Result<RoomReply> {
        envelope.validate()?;
        let mut interrupted = self.interrupted.subscribe();
        let revision = *interrupted.borrow();
        if matches!(envelope.request, Request::Status {}) {
            return if envelope.target == Target::Room {
                self.status_response()
            } else {
                self.room.invoke(envelope).await
            };
        }
        if self.closing.load(Ordering::Acquire) {
            return Err(Error::new(ErrorCode::NotReady, "Agent is closing the room"));
        }
        if !envelope.request.mutating() {
            return self.room.invoke(envelope).await;
        }
        let killing = matches!(envelope.request, Request::Kill {});
        if !killing && self.closing_game.load(Ordering::Acquire) {
            return Err(Error::new(
                ErrorCode::Busy,
                "scheduled room shutdown is pending",
            ));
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
            Request::Stop { .. } | Request::GentlemanShutdown { .. }
                if maintenance.phase != ModPhase::Updating => {}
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
        let (permit, kill_slot) = if killing {
            (None, Some(self.room.reserve_request()?))
        } else {
            let permit =
                self.mutation.clone().try_acquire_owned().map_err(|_| {
                    Error::new(ErrorCode::Busy, "another room operation is running")
                })?;
            (Some(permit), None)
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
            let reservation = crate::room::StopIntent::for_request(&context.id, &envelope.request)
                .map(|intent| self.room.reserve_stop(intent))
                .transpose()?;
            if matches!(
                envelope.request,
                Request::Stop { .. }
                    | Request::GentlemanShutdown { .. }
                    | Request::Restart { .. }
                    | Request::Kill {}
            ) {
                self.pending_start.lock().unwrap().take();
            }
            let observation = self
                .room
                .begin_operation(&operation, &mut context, "accepted");
            history.current = Some(operation.clone());
            if killing {
                self.bump_interrupted();
            }
            (reservation, observation)
        };
        let controller = self.clone();
        let wake_policy = configuration_edit
            || reservation.is_some()
            || matches!(envelope.request, Request::Start {});
        let worker = tokio::spawn(async move {
            let result = if let Some(slot) = kill_slot {
                controller
                    .room
                    .kill_reserved(slot, &context)
                    .await
                    .map(|reply| (reply, "completed"))
            } else {
                tokio::select! {
                    biased;
                    _ = interrupted.changed() => Err(Error::new(ErrorCode::Unknown, "operation wait was interrupted by room shutdown")),
                    result = controller.execute(envelope, &context, reservation) => result,
                }
            };
            controller.room.finish_operation(
                &operation,
                &context,
                observation,
                result.as_ref().map(|(_, outcome)| *outcome),
            );
            let result = result.map(|(reply, _)| reply);
            let mut completed = operation;
            completed.complete(&result);
            let mut history = controller.operations.lock().unwrap();
            history
                .current
                .take_if(|current| current.id == completed.id);
            history.last = Some(completed);
            drop(history);
            drop(permit);
            if wake_policy {
                if matches!(
                    result,
                    Ok(RoomReply::Restarted { .. }
                        | RoomReply::Policy(_)
                        | RoomReply::Configured {
                            policy_changed: true,
                            ..
                        })
                ) {
                    controller.mod_check_requested.notify_one();
                }
                controller.changed.notify_one();
            }
            result
        });
        tokio::time::timeout(wait, worker)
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
    ) -> model::Result<(RoomReply, &'static str)> {
        // The retained worker waits for the room; only invoke applies the caller's deadline.
        envelope.timeout = None;
        let mut outcome = "completed";
        let reply = match &envelope.request {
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
                self.status_response()
            }
            Request::Restart { notice } => {
                let stopped = self
                    .stop(notice.clone(), Some(context), reservation)
                    .await?
                    .into_stopped()?;
                let phase = self.start(Some(context)).await?;
                Ok(RoomReply::Restarted {
                    stopped,
                    restart: phase == Phase::Running,
                })
            }
            Request::Stop { .. } | Request::GentlemanShutdown { .. } => {
                let result = reservation
                    .expect("stop reserved at admission")
                    .stop(envelope.request, context)
                    .await?;
                self.record_stop()?;
                self.request_exit(0);
                Ok(result)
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
                if let RoomReply::Configured { changed, .. } = &result
                    && changed
                        .iter()
                        .any(|file| file == Path::new(crate::mods::SETUP))
                {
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
        Ok((reply, outcome))
    }
}

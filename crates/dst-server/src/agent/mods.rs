use super::*;

impl Controller {
    pub(super) fn record_mod_transition(
        &self,
        before: &policy::ModMaintenance,
        after: &policy::ModMaintenance,
        reason: &str,
        context: Option<&OperationContext>,
    ) {
        let summary = |state: &policy::ModMaintenance| {
            json!({
                "phase": state.phase,
                "attempts": state.attempts,
                "origin": state.origin,
                "manual": state.manual,
                "resume_game": state.resume_game,
                "unavailable": state.phase == ModPhase::Verifying && state.error.is_some(),
            })
        };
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
        self.room.record_management(
            "dst.mod.maintenance",
            json!({
                "reason": reason,
                "previous_phase": before.phase,
                "phase": after.phase,
                "attempts": after.attempts,
                "origin": after.origin.as_ref().or(before.origin.as_ref()),
                "previous_origin": (before.origin != after.origin).then_some(&before.origin),
                "manual": after.manual,
                "resume_game": after.resume_game,
                "verification_unavailable": after.phase == ModPhase::Verifying && after.error.is_some(),
            }),
            if after.phase == ModPhase::Failed {
                "ERROR"
            } else {
                "INFO"
            },
            context,
        );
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
                self.room.record_management(
                    "dst.mod.maintenance",
                    json!({
                        "reason": "target_changed",
                        "origin": after.origin.as_ref().or(before.origin.as_ref()),
                        "mod_id": id,
                        "shard": shard,
                        "previous_version": previous.filter(|target| target.shards.contains(shard)).map(|target| &target.version),
                        "version": current.filter(|target| target.shards.contains(shard)).map(|target| &target.version),
                    }),
                    "INFO",
                    context,
                );
            }
        }
    }

    pub(super) fn inspect_mod_setup(
        lock: &mut crate::files::RoomLock,
        mods: &mut policy::ModMaintenance,
    ) {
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

    fn record_mod_check(
        &self,
        before: &crate::mods::monitor::Check,
        after: &crate::mods::monitor::Check,
    ) {
        if before.error.is_some() != after.error.is_some() {
            self.room.record_management(
                "dst.mod.maintenance",
                json!({
                    "reason": "check_availability",
                    "available": after.error.is_none(),
                    "error": after.error,
                }),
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
                        "declared": versions.and_then(|versions| versions.declared.as_ref()).filter(|value| crate::mods::valid_version(value)),
                        "loaded": shard.and_then(|shard| versions.and_then(|versions| versions.loaded.get(shard))).filter(|value| crate::mods::valid_version(value)),
                        "target": report.targets.get(id).map(|target| &target.version),
                        "available": !report.unavailable.contains_key(id) && report.error.is_none(),
                    })
                };
                let current = summary(after);
                if summary(before) != current {
                    self.room.record_management(
                        "dst.mod.maintenance",
                        json!({
                            "reason": "check_changed",
                            "mod_id": id,
                            "shard": shard,
                            "comparison": current,
                        }),
                        "INFO",
                        None,
                    );
                }
            }
        }
    }

    pub(super) async fn check_mods(
        &self,
        client: &std::result::Result<crate::steam::SteamClient, crate::steam::Error>,
    ) {
        let before = self.room.status();
        let history = self.operations.lock().unwrap().clone();
        if before.phase != Phase::Running
            || history.current.is_some()
            || before.operations.current.is_some()
            || self.closing.load(Ordering::Acquire)
        {
            return;
        }
        let read = || {
            let document = self.room.reader().read_state().ok()?;
            let (policy, state) = policy::decode(&document).ok()?;
            Some((policy, state.mods))
        };
        let Some(snapshot) = read() else {
            return;
        };
        let (policy, maintenance) = &snapshot;
        if !(policy.mod_auto_update || maintenance.manual)
            || !matches!(maintenance.phase, ModPhase::Idle | ModPhase::Verifying)
        {
            return;
        }
        let result = crate::mods::monitor::check(&self.room, client, &maintenance.targets).await;
        let Ok(permit) = self.mutation.clone().try_acquire_owned() else {
            return;
        };
        let unchanged = || {
            before == self.room.status()
                && history == *self.operations.lock().unwrap()
                && !self.closing.load(Ordering::Acquire)
        };
        let report = result.unwrap_or_else(|error| crate::mods::monitor::Check {
            checked_at: Some(Utc::now()),
            error: Some(error.to_string()),
            ..Default::default()
        });
        let verifying = maintenance.phase == ModPhase::Verifying;
        if verifying {
            let mut current = false;
            let verification = self.room.with_lock(|lock| {
                lock.update_state(|document| {
                    let (active, mut state) = policy::decode(document)?;
                    current = unchanged() && active == *policy && state.mods == *maintenance;
                    if current {
                        state.verify_mod_update(
                            Utc::now(),
                            report.verification(&maintenance.targets),
                        )?;
                        state.write_to(document)?;
                    }
                    Ok(state.mods)
                })
            });
            if !current {
                return;
            }
            match verification {
                Ok(after) => self.record_mod_transition(maintenance, &after, "verification", None),
                Err(error) => *self.error.lock().unwrap() = Some(error.to_string()),
            }
        } else if !unchanged() || read().as_ref() != Some(&snapshot) {
            return;
        }
        let previous = std::mem::replace(&mut *self.mod_check.lock().unwrap(), report.clone());
        self.record_mod_check(&previous, &report);
        drop(permit);
        if verifying || previous.targets != report.targets {
            self.changed.notify_one();
        }
    }

    pub(super) async fn manual_mod_update(
        &self,
        restart: bool,
        notice: Option<model::Countdown>,
        context: Option<&OperationContext>,
        reservation: Option<StopReservation>,
    ) -> model::Result<RoomReply> {
        self.update_policy("manual_request", context, |_, state| {
            state
                .mods
                .request(restart, context.map(|ctx| ctx.id.as_str()))
        })?;
        self.pending_start.lock().unwrap().take();
        self.stop(notice, context, reservation).await?;
        Ok(RoomReply::Queued {
            queued: true,
            restart,
        })
    }
}

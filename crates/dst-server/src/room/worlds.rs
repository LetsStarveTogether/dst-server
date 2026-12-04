//! Save, inspect and reload native worlds using the current shard identities.
use super::*;
use crate::recovery::Snapshot;

#[derive(serde::Deserialize)]
struct SnapshotPage {
    session_id: String,
    snapshots: Vec<Snapshot>,
    has_more: bool,
}

fn clock_day(metadata: &Value) -> Option<u64> {
    metadata["clock"]["cycles"].as_u64()?.checked_add(1)
}

fn snapshot_metadata(
    room: &RoomReader,
    shard: &str,
    session: &str,
    snapshot: &Snapshot,
) -> Option<Value> {
    let (_, path) =
        crate::saves::snapshot_file(shard, session, snapshot.world_file.as_deref()?).ok()?;
    if !recovery::nonempty_world_file(room, &path) {
        return None;
    }
    let source = room
        .read_optional_text(path.with_extension("meta"))
        .ok()??;
    let mut metadata = crate::lua::parse_return_table(&source).ok()?;
    if let Some(day) = clock_day(&metadata) {
        metadata["day"] = json!(day);
    }
    Some(metadata)
}

fn snapshot_record(snapshot: &Snapshot, metadata: Option<Value>) -> Value {
    json!({"snapshot_id":snapshot.snapshot_id, "world_file":snapshot.world_file, "metadata":metadata})
}

impl Room {
    pub(super) async fn save(&self) -> Result<Value> {
        self.submit_save().await?.1.map_err(driver_error)
    }

    /// Submit one coordinated save, then let the host confirm its exact files.
    pub async fn save_map_snapshot(&self) -> Result<crate::maps::SaveReceipt> {
        let (receipt, outcome) = self.submit_save().await?;
        match outcome {
            Ok(_) => Ok(receipt),
            // The save may have taken effect before a Mod failed or the reply was lost.
            Err(error)
                if error.written
                    && matches!(
                        error.code,
                        DriverErrorCode::Unknown
                            | DriverErrorCode::Timeout
                            | DriverErrorCode::Transport
                            | DriverErrorCode::Protocol
                    ) =>
            {
                Ok(receipt)
            }
            Err(error) => Err(driver_error(error)),
        }
    }

    async fn submit_save(
        &self,
    ) -> Result<(
        crate::maps::SaveReceipt,
        std::result::Result<Value, DriverError>,
    )> {
        let initial = self.ready_worlds()?;
        let master = self.master();
        let target = self.runtime_snapshot(&master, &initial[&master]).await?;
        for (name, world) in &initial {
            if name == &master {
                continue;
            }
            let snapshot = self.runtime_snapshot(name, world).await?;
            if snapshot > target {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "a secondary snapshot is ahead of the master; saving could roll it backward",
                )
                .with_details(
                    json!({"shard":name,"snapshot_id":snapshot,"master_snapshot_id":target}),
                ));
            }
        }
        self.require_current_worlds(&initial)?;
        let receipt = crate::maps::SaveReceipt {
            snapshot_id: target,
            sessions_by_shard: initial
                .into_iter()
                .map(|(name, world)| (name, world.session_id))
                .collect(),
        };
        let reply = self
            .driver(&master)?
            .submit_now(
                "save",
                json!({"session_id":receipt.sessions_by_shard[&master],"snapshot_id":target}),
                COMMAND,
            )
            .await
            .map_err(driver_error)?;
        Ok((receipt, reply.await))
    }

    async fn runtime_snapshot(&self, shard: &str, expected: &SessionIdentity) -> Result<u64> {
        let runtime = self.native(shard, "runtime", json!({})).await?;
        if runtime["session_id"].as_str() != Some(expected.session_id.as_str()) {
            return Err(Error::new(
                ErrorCode::StaleReference,
                format!("world session changed on {shard} before save"),
            ));
        }
        runtime["snapshot"]
            .as_u64()
            .ok_or_else(|| Error::new(ErrorCode::Protocol, "runtime snapshot is missing"))
    }

    async fn snapshot_page(
        &self,
        shard: &str,
        expected: &SessionIdentity,
        limit: u64,
        before: Option<u64>,
    ) -> Result<SnapshotPage> {
        let reply = self
            .native(
                shard,
                "list_snapshots",
                json!({"limit":limit,"before":before}),
            )
            .await?;
        let page: SnapshotPage = serde_json::from_value(reply)
            .map_err(|_| Error::new(ErrorCode::Protocol, "invalid native snapshot catalog"))?;
        if page.session_id != expected.session_id
            || identity(&self.driver(shard)?.snapshot())? != *expected
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "snapshot catalog belongs to another world session",
            ));
        }
        for snapshot in &page.snapshots {
            if snapshot.snapshot_id > MAX_SAFE_INTEGER {
                return Err(Error::new(
                    ErrorCode::Protocol,
                    "invalid native snapshot identifier",
                ));
            }
            if let Some(file) = &snapshot.world_file
                && !crate::saves::snapshot_file(shard, &page.session_id, file)
                    .is_ok_and(|(id, _)| id == snapshot.snapshot_id)
            {
                return Err(Error::new(
                    ErrorCode::Protocol,
                    "native snapshot path does not match its session and ID",
                ));
            }
        }
        Ok(page)
    }

    pub(super) async fn snapshots(
        &self,
        shard: &str,
        limit: u64,
        before: Option<u64>,
    ) -> Result<Value> {
        let initial = identity(&self.driver(shard)?.snapshot())?;
        let page = self.snapshot_page(shard, &initial, limit, before).await?;
        let snapshots: Vec<_> = page
            .snapshots
            .iter()
            .map(|snapshot| {
                snapshot_record(
                    snapshot,
                    snapshot_metadata(self.reader(), shard, &page.session_id, snapshot),
                )
            })
            .collect();
        if identity(&self.driver(shard)?.snapshot())? != initial {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "world changed while reading snapshot metadata",
            ));
        }
        Ok(json!({"session_id":page.session_id, "snapshots":snapshots, "has_more":page.has_more}))
    }

    async fn complete_snapshot(
        &self,
        id: u64,
        sessions: &BTreeMap<String, SessionIdentity>,
        day: Option<u64>,
    ) -> Result<bool> {
        let master = self.master();
        for (name, identity) in sessions {
            if day.is_some() && name == &master {
                continue; // The master catalog already matched this day.
            }
            let page = self.snapshot_page(name, identity, 1, Some(id + 1)).await?;
            let Some(snapshot) = page
                .snapshots
                .first()
                .filter(|snapshot| snapshot.snapshot_id == id && snapshot.world_file.is_some())
            else {
                return Ok(false);
            };
            if let Some(day) = day
                && snapshot_metadata(self.reader(), name, &identity.session_id, snapshot)
                    .as_ref()
                    .and_then(clock_day)
                    != Some(day)
            {
                return Ok(false);
            }
        }
        Ok(self.has_snapshot_files(id, sessions))
    }

    fn has_snapshot_files(&self, id: u64, sessions: &BTreeMap<String, SessionIdentity>) -> bool {
        sessions.iter().all(|(name, identity)| {
            let file = Path::new(name)
                .join("save/session")
                .join(&identity.session_id)
                .join(format!("{id:010}"));
            recovery::nonempty_world_file(self.reader(), &file)
        })
    }
    async fn select_snapshot(
        &self,
        mut count: u64,
        day: Option<u64>,
        sessions: &BTreeMap<String, SessionIdentity>,
    ) -> Result<Value> {
        let mut before = None;
        let mut selected = None;
        let master = self.master();
        for _ in 0..64 {
            let page = self
                .snapshot_page(&master, &sessions[&master], 100, before)
                .await?;
            let candidates = page
                .snapshots
                .iter()
                .filter(|snapshot| snapshot.snapshot_id != 0 && snapshot.world_file.is_some());
            if let Some(day) = day {
                // Each native page is newest first. Keep only its earliest complete match.
                for snapshot in candidates.rev() {
                    let metadata =
                        snapshot_metadata(self.reader(), &master, &page.session_id, snapshot);
                    if metadata.as_ref().and_then(clock_day) == Some(day)
                        && self
                            .complete_snapshot(snapshot.snapshot_id, sessions, Some(day))
                            .await?
                    {
                        selected = Some(snapshot_record(snapshot, metadata));
                        break;
                    }
                }
            } else {
                for snapshot in candidates {
                    if count > 0 {
                        count -= 1;
                        continue;
                    }
                    if !self
                        .complete_snapshot(snapshot.snapshot_id, sessions, None)
                        .await?
                    {
                        return Err(Error::new(
                            ErrorCode::NotFound,
                            "requested snapshot is missing from a configured shard",
                        ));
                    }
                    return Ok(snapshot_record(
                        snapshot,
                        snapshot_metadata(self.reader(), &master, &page.session_id, snapshot),
                    ));
                }
            }
            if !page.has_more {
                return selected.ok_or_else(|| {
                    Error::new(
                        ErrorCode::NotFound,
                        "no complete room snapshot matches the requested target",
                    )
                });
            }
            let next = page
                .snapshots
                .last()
                .map(|snapshot| snapshot.snapshot_id)
                .ok_or_else(|| {
                    Error::new(ErrorCode::Protocol, "snapshot catalog did not advance")
                })?;
            if before.is_some_and(|before| next >= before) {
                return Err(Error::new(
                    ErrorCode::Protocol,
                    "snapshot catalog did not advance",
                ));
            }
            before = Some(next);
        }
        Err(Error::new(
            ErrorCode::Overflow,
            "snapshot selection exceeds 6400 entries",
        ))
    }
    fn require_current_worlds(&self, expected: &BTreeMap<String, SessionIdentity>) -> Result<()> {
        if self.ready_worlds()? == *expected {
            Ok(())
        } else {
            Err(Error::new(
                ErrorCode::StaleReference,
                "world changed before command dispatch",
            ))
        }
    }

    pub(crate) async fn sample_presence(
        &self,
        status: &RoomStatus,
        inputs: &mut crate::policy::Inputs,
    ) -> Result<()> {
        let deadline = Instant::now() + SAMPLE_TIMEOUT;
        let replies = join_all(
            status
                .shards
                .iter()
                .map(|shard| self.native_until(&shard.name, "presence", json!({}), deadline)),
        )
        .await;
        let mut first_error = None;
        for (shard, reply) in status.shards.iter().zip(replies) {
            let recorded = reply.and_then(|value| {
                let identity = shard.identity.as_ref().ok_or_else(|| {
                    Error::new(ErrorCode::NotReady, "native world session is unavailable")
                })?;
                inputs
                    .record_presence(&shard.name, &identity.session_id, shard.is_master, value)
                    .map_err(|error| {
                        Error::new(
                            ErrorCode::Protocol,
                            format!("invalid {} presence: {error}", shard.name),
                        )
                    })
            });
            if let Err(error) = recorded {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    async fn confirm_empty_for_regeneration(
        &self,
        worlds: &BTreeMap<String, SessionIdentity>,
        idle: Option<&IdleRegeneration>,
    ) -> Result<bool> {
        let mut inputs = crate::policy::Inputs {
            game_running: true,
            expected_shards: worlds.keys().cloned().collect(),
            ..Default::default()
        };
        let sample = self.sample_presence(&self.status(), &mut inputs).await;
        let current = self.require_current_worlds(worlds);
        inputs.all_ready = current.is_ok();
        if let Some(idle) = idle {
            return idle
                .clock
                .lock()
                .unwrap()
                .confirm_regeneration(chrono::Utc::now(), &inputs, &idle.expected_sessions)
                .map_err(|error| Error::new(ErrorCode::Protocol, error.to_string()));
        }
        sample?;
        current?;
        if inputs.reliable_empty() {
            Ok(true)
        } else {
            Err(Error::new(
                ErrorCode::Conflict,
                "regeneration requires a current empty observation from every shard",
            ))
        }
    }

    pub(super) async fn reload(
        &self,
        target: &Target,
        request: &Request,
        idle: Option<&IdleRegeneration>,
    ) -> Result<Value> {
        let initial = self.ready_worlds()?;
        let mut shard = self.master();
        let mut method = request.method();
        let mut args = request.arguments()?;
        let mut selected = None;
        let mut snapshot_id = None;
        match request {
            Request::Reset {} | Request::Rollback { .. } | Request::RollbackToDay { .. } => {
                let count = if let Request::Rollback { count } = request {
                    *count
                } else {
                    0
                };
                let day = if let Request::RollbackToDay { day } = request {
                    Some(*day)
                } else {
                    None
                };
                let snapshot = self.select_snapshot(count, day, &initial).await?;
                snapshot_id = snapshot["snapshot_id"].as_u64();
                args = json!({"session_id":initial[&shard].session_id,"snapshot_id":snapshot_id});
                method = "rollback_to_snapshot";
                selected = Some(snapshot);
            }
            Request::RollbackToSnapshot {
                session_id,
                snapshot_id: id,
            } => {
                if &initial[&shard].session_id != session_id {
                    return Err(Error::new(
                        ErrorCode::StaleReference,
                        "rollback target belongs to another world session",
                    ));
                }
                if !self.complete_snapshot(*id, &initial, None).await? {
                    return Err(Error::new(
                        ErrorCode::NotFound,
                        "rollback target is incomplete",
                    ));
                }
                snapshot_id = Some(*id);
            }
            Request::RegenerateShard { .. } => {
                if let Target::Shard(name) = target {
                    shard = name.clone();
                }
            }
            _ => {}
        }
        if snapshot_id.is_some_and(|id| !self.has_snapshot_files(id, &initial)) {
            return Err(Error::new(
                ErrorCode::NotFound,
                "rollback target is incomplete",
            ));
        }
        if matches!(
            request,
            Request::Regenerate {
                require_empty: Some(true),
                ..
            }
        ) {
            if !self.confirm_empty_for_regeneration(&initial, idle).await? {
                return Ok(Value::Bool(false));
            }
        } else {
            self.require_current_worlds(&initial)?;
        }
        let deadline = Instant::now() + Duration::from_secs_f64(RELOAD_TIMEOUT);
        let reply = self
            .driver(&shard)?
            .submit_now(method, native_arguments(args), COMMAND)
            .await
            .map_err(driver_error)?;
        // After the frame is written, cancellation can discard the reply but not the reset.
        if let Some(idle) = idle
            && let Some(last) = &mut idle.clock.lock().unwrap().last
            && last.sessions == idle.expected_sessions
        {
            last.last_active_at = last.last_active_at.max(chrono::Utc::now());
        }
        let dispatch_error = match reply.await {
            Ok(_) => None,
            Err(error)
                if error.written
                    && matches!(
                        error.code,
                        DriverErrorCode::Unknown
                            | DriverErrorCode::Timeout
                            | DriverErrorCode::Transport
                            | DriverErrorCode::Protocol
                    ) =>
            {
                Some(driver_error(error))
            }
            Err(error) => return Err(driver_error(error)),
        };
        self.set_phase(Phase::Starting, None);
        self.confirm_reload(request, &shard, &initial, snapshot_id, deadline)
            .await
            .map_err(|cause| {
                let mut error = unconfirmed(method, &shard, cause);
                if let Some(dispatch) = dispatch_error {
                    error.details["dispatch"] = json!(dispatch);
                }
                error
            })?;
        self.set_phase(Phase::Running, None);
        Ok(selected.unwrap_or(Value::Null))
    }

    async fn confirm_reload(
        &self,
        request: &Request,
        shard: &str,
        initial: &BTreeMap<String, SessionIdentity>,
        snapshot_id: Option<u64>,
        deadline: Instant,
    ) -> Result<()> {
        let drivers = self.drivers();
        futures::future::try_join_all(drivers.iter().map(|(name, driver)| async move {
            let reloading = !matches!(request, Request::RegenerateShard { .. }) || name == shard;
            let generation = reloading.then(|| initial[name].generation);
            driver
                .ready_after(generation, deadline)
                .await
                .map(drop)
                .map_err(|error| shard_check(name, "ready", driver_error(error)))
        }))
        .await?;
        self.wait_ready(deadline, snapshot_id.is_some()).await?;
        for (name, driver) in drivers {
            let state = driver.snapshot();
            let context = |error| shard_check(&name, "runtime", error);
            let current = identity(&state).map_err(context)?;
            let regenerating = matches!(request, Request::Regenerate { .. })
                || matches!(request, Request::RegenerateShard { .. }) && name == shard;
            if (current.session_id != initial[&name].session_id) != regenerating {
                return Err(context(Error::new(
                    ErrorCode::StaleReference,
                    "reloaded world has an unexpected session identity",
                )));
            }
            if let Some(id) = snapshot_id
                && state
                    .runtime
                    .as_ref()
                    .and_then(|runtime| runtime["snapshot"].as_u64())
                    != Some(id + 1)
            {
                return Err(context(Error::new(
                    ErrorCode::Conflict,
                    "reloaded world did not confirm the requested snapshot",
                )));
            }
        }
        Ok(())
    }
}

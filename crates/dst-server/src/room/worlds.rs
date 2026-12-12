//! Save, inspect and reload native worlds using the current shard identities.
use super::*;
use crate::{driver::Runtime, policy::Presence, recovery::Snapshot, saves::SnapshotPage};

// The game reads its driver options again before loading the next Lua world.
// Restore them even if a later shard fails preparation or dispatch is cancelled.
struct SeededReload<'a> {
    room: &'a Room,
    restore: Vec<(String, Vec<u8>)>,
}

impl Drop for SeededReload<'_> {
    fn drop(&mut self) {
        for (name, options) in &self.restore {
            if let Err(error) = self
                .room
                .with_lock(|lock| lock.write_driver_options(name, options))
            {
                self.room.record_operation_failure(&error, None);
            }
        }
    }
}

pub(super) fn presence_reply(mut value: Value) -> Result<(Presence, Option<u64>)> {
    // Serde flatten buffers Lua's 17-digit decimals as maps under arbitrary_precision.
    let fields = value
        .as_object_mut()
        .ok_or_else(|| Error::new(ErrorCode::Protocol, "invalid native presence result"))?;
    let day = native_result("presence", fields.remove("day").unwrap_or_default())?;
    Ok((native_result("presence", value)?, day))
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
        metadata["day"] = day.into();
    }
    Some(metadata)
}

impl Room {
    pub(super) async fn save(&self) -> Result<RoomReply> {
        let value = self.submit_save().await?.1.map_err(driver_error)?;
        native_result("save", value).map(RoomReply::Bool)
    }

    /// Submit one coordinated save, then let the host confirm its exact files.
    pub(crate) async fn save_map_snapshot(&self) -> Result<crate::maps::SaveReceipt> {
        let (receipt, outcome) = self.submit_save().await?;
        match outcome {
            Ok(_) => Ok(receipt),
            // The save may have taken effect before a Mod failed or the reply was lost.
            Err(error) if error.is_indeterminate_write() => Ok(receipt),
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
        let target = self
            .runtime_snapshot(&master, &initial[&master], None)
            .await?;
        for (name, world) in &initial {
            if name != &master {
                self.runtime_snapshot(name, world, Some(target)).await?;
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

    pub(super) async fn runtime(&self, shard: &str) -> Result<Runtime> {
        let reply = self.native(shard, "runtime", json!({})).await?;
        Runtime::parse(&reply).ok_or_else(|| {
            shard_check(
                shard,
                "runtime",
                Error::new(ErrorCode::Protocol, "invalid native runtime"),
            )
        })
    }

    async fn runtime_snapshot(
        &self,
        shard: &str,
        expected: &SessionIdentity,
        target: Option<u64>,
    ) -> Result<u64> {
        let runtime = self.runtime(shard).await?;
        crate::saves::save_snapshot(shard, &expected.session_id, &runtime, target)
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
        let page = SnapshotPage::parse(shard, reply, limit, before)?;
        if page.session_id != expected.session_id
            || identity(&self.driver(shard)?.snapshot())? != *expected
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "snapshot catalog belongs to another world session",
            ));
        }
        Ok(page)
    }

    pub(super) async fn snapshots(
        &self,
        shard: &str,
        limit: u64,
        before: Option<u64>,
    ) -> Result<RoomReply> {
        let initial = identity(&self.driver(shard)?.snapshot())?;
        let page = self.snapshot_page(shard, &initial, limit, before).await?;
        let snapshots: Vec<_> = page
            .snapshots
            .into_iter()
            .map(|snapshot| SnapshotRecord {
                metadata: snapshot_metadata(self.reader(), shard, &page.session_id, &snapshot),
                snapshot,
            })
            .collect();
        if identity(&self.driver(shard)?.snapshot())? != initial {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "world changed while reading snapshot metadata",
            ));
        }
        Ok(RoomReply::Snapshots(SnapshotList {
            session_id: page.session_id,
            snapshots,
            has_more: page.has_more,
        }))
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
    ) -> Result<SnapshotRecord> {
        let mut before = None;
        let mut selected = None;
        let master = self.master();
        for _ in 0..64 {
            let page = self
                .snapshot_page(&master, &sessions[&master], 100, before)
                .await?;
            let next = page.snapshots.last().map(|snapshot| snapshot.snapshot_id);
            let candidates = page
                .snapshots
                .into_iter()
                .filter(|snapshot| snapshot.snapshot_id != 0 && snapshot.world_file.is_some());
            if let Some(day) = day {
                // Each native page is newest first. Keep only its earliest complete match.
                for snapshot in candidates.rev() {
                    let metadata =
                        snapshot_metadata(self.reader(), &master, &page.session_id, &snapshot);
                    if metadata.as_ref().and_then(clock_day) == Some(day)
                        && self
                            .complete_snapshot(snapshot.snapshot_id, sessions, Some(day))
                            .await?
                    {
                        selected = Some(SnapshotRecord { snapshot, metadata });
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
                    let metadata =
                        snapshot_metadata(self.reader(), &master, &page.session_id, &snapshot);
                    return Ok(SnapshotRecord { snapshot, metadata });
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
            before = next;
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
                let context = |error| shard_check(&shard.name, "presence", error);
                let (presence, day) = presence_reply(value).map_err(context)?;
                if presence.session_id != identity.session_id {
                    return Ok(());
                }
                inputs
                    .record_presence(&shard.name, presence, day.filter(|_| shard.is_master))
                    .map_err(|error| context(Error::new(ErrorCode::Protocol, error.to_string())))
            });
            if let Err(error) = recorded {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    async fn observe_occupancy(
        &self,
        worlds: &BTreeMap<String, SessionIdentity>,
    ) -> (crate::policy::Inputs, Result<()>) {
        let mut inputs = crate::policy::Inputs {
            game_running: true,
            expected_shards: worlds.keys().cloned().collect(),
            ..Default::default()
        };
        let sample = self.sample_presence(&self.status(), &mut inputs).await;
        let current = self.require_current_worlds(worlds);
        inputs.all_ready = sample.is_ok() && current.is_ok();
        (inputs, sample.and(current))
    }

    pub(super) async fn occupied(&self) -> Result<bool> {
        let worlds = self.ready_worlds()?;
        let (inputs, result) = self.observe_occupancy(&worlds).await;
        result?;
        if !inputs.reliable() {
            return Err(Error::new(
                ErrorCode::NotReady,
                "cannot confirm occupancy on every shard",
            ));
        }
        Ok(!inputs.reliable_empty())
    }

    async fn confirm_empty(
        &self,
        worlds: &BTreeMap<String, SessionIdentity>,
        idle: Option<&IdleRegeneration>,
    ) -> Result<bool> {
        let (inputs, result) = self.observe_occupancy(worlds).await;
        if let Some(idle) = idle {
            return idle
                .clock
                .lock()
                .unwrap()
                .confirm_regeneration(chrono::Utc::now(), &inputs, &idle.expected_sessions)
                .map_err(|error| Error::new(ErrorCode::Protocol, error.to_string()));
        }
        result?;
        if inputs.reliable_empty() {
            Ok(true)
        } else {
            Err(Error::new(
                ErrorCode::Conflict,
                "regeneration requires a current empty observation from every shard",
            ))
        }
    }

    async fn check_seeds(
        &self,
        seeds: &BTreeMap<String, u32>,
        initial: &BTreeMap<String, SessionIdentity>,
    ) -> Result<()> {
        let build = crate::worldgen::vanilla::GAME_BUILD.to_string();
        let mut vanilla = BTreeMap::new();
        for (name, &seed) in seeds {
            if !initial.contains_key(name) {
                return Err(Error::invalid(
                    "seeds",
                    format!("unknown seed shard {name:?}"),
                ));
            }
            let runtime = self.driver(name)?.snapshot().runtime
                .filter(|runtime| runtime.seeded_regeneration)
                .ok_or_else(|| Error::new(
                    ErrorCode::Unsupported,
                    format!("rebuild the SDK script bundle on {name} before regenerating with a seed"),
                ))?;
            if runtime.app_version.as_ref() == Some(&build) {
                vanilla.insert(name.clone(), seed);
            }
        }
        if !vanilla.is_empty() {
            let directory = self.directory.clone();
            tokio::task::spawn_blocking(move || {
                crate::worldgen::check_regeneration(&directory, &vanilla)
            })
            .await
            .map_err(Error::internal)??;
        }
        Ok(())
    }

    fn prepare_seeds(
        &self,
        seeds: &BTreeMap<String, u32>,
        initial: &BTreeMap<String, SessionIdentity>,
    ) -> Result<SeededReload<'_>> {
        let mut pending = SeededReload {
            room: self,
            restore: Vec::new(),
        };
        for (name, &seed) in seeds {
            let world = &initial[name];
            let state = self.driver(name)?.snapshot();
            if identity(&state)? != *world {
                return Err(Error::new(
                    ErrorCode::StaleReference,
                    "world changed before command dispatch",
                ));
            }
            let original = self
                .options
                .encode(&state.nonce, None)
                .map_err(file_error)?;
            let next = self
                .options
                .encode(&state.nonce, Some((world.generation + 1, seed)))
                .map_err(file_error)?;
            self.with_lock(|lock| lock.write_driver_options(name, &next))?;
            pending.restore.push((name.clone(), original));
        }
        Ok(pending)
    }

    pub(super) async fn reload(
        &self,
        target: &Target,
        request: &Request,
        idle: Option<&IdleRegeneration>,
    ) -> Result<RoomReply> {
        let initial = self.ready_worlds()?;
        let shard = match (request, target) {
            (Request::RegenerateShard { .. }, Target::Shard(name)) => name.clone(),
            _ => self.master(),
        };
        let seeds = match request {
            Request::Regenerate { seeds, .. } => seeds.clone(),
            Request::RegenerateShard {
                seed: Some(seed), ..
            } => BTreeMap::from([(shard.clone(), *seed)]),
            _ => BTreeMap::new(),
        };
        if !seeds.is_empty() {
            self.check_seeds(&seeds, &initial).await?;
        }
        let selected = match request {
            Request::Reset {} => Some(self.select_snapshot(0, None, &initial).await?),
            Request::Rollback { count } => {
                Some(self.select_snapshot(*count, None, &initial).await?)
            }
            Request::RollbackToDay { day } => {
                Some(self.select_snapshot(0, Some(*day), &initial).await?)
            }
            _ => None,
        };
        let snapshot_id = if let Request::RollbackToSnapshot {
            session_id,
            snapshot_id,
        } = request
        {
            if &initial[&shard].session_id != session_id {
                return Err(Error::new(
                    ErrorCode::StaleReference,
                    "rollback target belongs to another world session",
                ));
            }
            if !self.complete_snapshot(*snapshot_id, &initial, None).await? {
                return Err(Error::new(
                    ErrorCode::NotFound,
                    "rollback target is incomplete",
                ));
            }
            Some(*snapshot_id)
        } else {
            selected.as_ref().map(|record| record.snapshot.snapshot_id)
        };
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
            if !self.confirm_empty(&initial, idle).await? {
                return Ok(RoomReply::Bool(false));
            }
        } else {
            self.require_current_worlds(&initial)?;
        }
        let deadline = Instant::now() + Duration::from_secs_f64(RELOAD_TIMEOUT);
        let (method, mut args) = if let Some(id) = snapshot_id {
            (
                "rollback_to_snapshot",
                json!({"session_id":initial[&shard].session_id,"snapshot_id":id}),
            )
        } else {
            (request.method(), request.arguments()?)
        };
        if let Some(fields) = args.as_object_mut() {
            fields.remove("seeds");
            fields.remove("seed");
        }
        let _pending = self.prepare_seeds(&seeds, &initial)?;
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
            Err(error) if error.is_indeterminate_write() => Some(driver_error(error)),
            Err(error) => return Err(driver_error(error)),
        };
        self.set_phase(Phase::Starting, None);
        self.confirm_reload(request, &shard, &initial, &seeds, snapshot_id, deadline)
            .await
            .map_err(|cause| {
                self.record_operation_failure(&cause, None);
                unconfirmed(method, &shard, cause, dispatch_error)
            })?;
        self.set_phase(Phase::Running, None);
        Ok(selected.map_or(RoomReply::Done, RoomReply::Snapshot))
    }

    async fn confirm_reload(
        &self,
        request: &Request,
        shard: &str,
        initial: &BTreeMap<String, SessionIdentity>,
        seeds: &BTreeMap<String, u32>,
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
            if let Some(&seed) = seeds.get(&name)
                && state.runtime.as_ref().and_then(|runtime| runtime.seed) != Some(i64::from(seed))
            {
                return Err(context(Error::new(
                    ErrorCode::Conflict,
                    format!("regenerated world did not confirm seed {seed}"),
                )));
            }
            if let Some(id) = snapshot_id
                && state.runtime.as_ref().map(|runtime| runtime.snapshot) != Some(id + 1)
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

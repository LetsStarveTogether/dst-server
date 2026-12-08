//! Native control and peer observations for all game processes in this room.
use super::*;
use crate::driver::{Health, Peer};
use futures::future::try_join_all;

struct ShardConnections {
    id: String,
    ready: BTreeSet<String>,
}

impl ShardConnections {
    async fn read(
        name: &str,
        driver: &Driver,
        state: &DriverState,
        verify_snapshot: bool,
        deadline: Instant,
    ) -> Result<Self> {
        let command_deadline = || deadline.min(Instant::now() + COMMAND);
        let session = state.runtime.as_ref().map(|runtime| &runtime.session_id);
        if verify_snapshot || session.is_none() || session != state.session_id.as_ref() {
            driver
                .request_until("runtime", json!({}), command_deadline())
                .await
                .map_err(|error| shard_check(name, "runtime", driver_error(error)))?;
        }

        let peers = driver
            .request_until(
                "connected_shards",
                json!({"current_name":name}),
                command_deadline(),
            )
            .await
            .map_err(|error| shard_check(name, "connected_shards", driver_error(error)))?;
        let (id, peers) = Peer::parse(&peers, name).ok_or_else(|| {
            shard_check(
                name,
                "connected_shards",
                Error::new(ErrorCode::Protocol, "invalid native shard connections"),
            )
        })?;
        let ready = peers
            .into_iter()
            .filter(|peer| peer.ready)
            .map(|peer| peer.id.to_owned())
            .collect();
        Ok(Self {
            id: id.to_owned(),
            ready,
        })
    }
}

struct ConnectionProbe {
    generation: Option<u64>,
    peers: Result<ShardConnections>,
}

impl ConnectionProbe {
    async fn all(
        drivers: &BTreeMap<String, Driver>,
        verify_snapshot: bool,
        deadline: Instant,
    ) -> Result<Vec<Self>> {
        try_join_all(
            drivers
                .iter()
                .map(|(name, driver)| Self::read(name, driver, verify_snapshot, deadline)),
        )
        .await
    }

    async fn read(
        name: &str,
        driver: &Driver,
        verify_snapshot: bool,
        deadline: Instant,
    ) -> Result<Self> {
        let state = driver
            .ready_after(None, deadline)
            .await
            .map_err(|error| shard_check(name, "ready", driver_error(error)))?;
        let peers = ShardConnections::read(name, driver, &state, verify_snapshot, deadline).await;
        Ok(Self {
            generation: state.generation,
            peers,
        })
    }
}

impl Room {
    pub async fn refresh_health(self: &Arc<Self>) -> Result<()> {
        let drivers = self.drivers();
        self.probe_health(&drivers).await.inspect_err(|error| {
            let failed = error.failed_shards();
            self.status.send_modify(|status| {
                for shard in &mut status.shards {
                    if (failed.is_empty() || failed.contains(&shard.name))
                        && shard.readiness.missing_shards.is_empty()
                        && drivers
                            .get(&shard.name)
                            .is_some_and(|driver| shard.pid == Some(driver.pid()))
                    {
                        // Only a valid connection report can confirm the shard's own identity.
                        shard.readiness.missing_shards.push(shard.name.clone());
                    }
                }
            });
        })
    }

    async fn probe_health(&self, drivers: &BTreeMap<String, Driver>) -> Result<()> {
        let deadline = Instant::now() + SAMPLE_TIMEOUT;
        let checks = join_all(drivers.iter().map(|(name, driver)| async move {
            let health = driver
                .request_until("health", json!({}), deadline)
                .await
                .map_err(driver_error)?;
            let health = Health::parse(&health)
                .ok_or_else(|| Error::new(ErrorCode::Protocol, "invalid shard health"))?;
            if !health.control_ready {
                return Err(Error::new(
                    ErrorCode::NotReady,
                    "shard control is unhealthy",
                ));
            }
            Ok(ConnectionProbe::read(name, driver, false, deadline).await)
        }))
        .await;

        let mut failures = BTreeMap::new();
        let mut probes = Vec::new();
        for (shard, check) in drivers.keys().zip(checks) {
            match check {
                Ok(probe) => probes.push(probe),
                Err(error) => {
                    failures.insert(shard.clone(), error);
                }
            }
        }
        if probes.is_empty() || !failures.is_empty() {
            let code = failures
                .values()
                .next()
                .map_or(ErrorCode::NotReady, |error| error.code);
            return Err(Error::new(code, "required shard health check failed")
                .with_context(ErrorContext::Health(failures)));
        }
        let probes = probes.into_iter().collect::<Result<Vec<_>>>()?;
        self.wait_for_connections(drivers, deadline, false, probes)
            .await
    }

    pub(super) async fn wait_ready(&self, deadline: Instant, verify_snapshot: bool) -> Result<()> {
        let drivers = self.drivers();
        let probes = ConnectionProbe::all(&drivers, verify_snapshot, deadline).await?;
        self.wait_for_connections(&drivers, deadline, verify_snapshot, probes)
            .await
    }

    async fn wait_for_connections(
        &self,
        drivers: &BTreeMap<String, Driver>,
        deadline: Instant,
        verify_snapshot: bool,
        mut probes: Vec<ConnectionProbe>,
    ) -> Result<()> {
        loop {
            let states: Vec<_> = drivers.values().map(Driver::snapshot).collect();
            let stable = states
                .iter()
                .zip(&probes)
                .all(|(state, probe)| state.ready && state.generation == probe.generation);
            let peers = probes
                .into_iter()
                .map(|probe| probe.peers)
                .collect::<Result<Vec<_>>>();
            match peers {
                Ok(peers) if stable && self.update_connections(&states, &peers)? => return Ok(()),
                // Synchronizing snapshots can reload a shard during these reads.
                Err(error)
                    if error.code == ErrorCode::NotReady
                        || error.code == ErrorCode::StaleReference && !stable => {}
                Err(error) => return Err(error),
                _ => {}
            }
            tokio::time::sleep_until(deadline.min(Instant::now() + Duration::from_millis(250)))
                .await;
            if Instant::now() >= deadline {
                let shards = self
                    .status()
                    .shards
                    .into_iter()
                    .filter(|shard| !shard.readiness.ready())
                    .map(|shard| shard.name)
                    .collect();
                return Err(Error::new(
                    ErrorCode::Timeout,
                    "configured shard connections did not become ready",
                )
                .with_context(ErrorContext::Check {
                    command: "connected_shards".into(),
                    shards,
                    cause: Box::default(),
                }));
            }
            probes = ConnectionProbe::all(drivers, verify_snapshot, deadline).await?;
        }
    }

    fn update_connections(
        &self,
        states: &[DriverState],
        peers: &[ShardConnections],
    ) -> Result<bool> {
        let master = self.master();
        let mut ids = BTreeMap::new();
        for (state, view) in states.iter().zip(peers) {
            self.observe_driver(state);
            let Some(runtime) = &state.runtime else {
                return Ok(false);
            };
            let conflict = |command, message| {
                shard_check(
                    &state.shard,
                    command,
                    Error::new(ErrorCode::Conflict, message),
                )
            };
            if runtime.is_master_shard != (state.shard == master) {
                return Err(conflict(
                    "runtime",
                    "native master role disagrees with the room configuration",
                ));
            }
            if view.id != runtime.shard_id {
                return Err(conflict(
                    "connected_shards",
                    "current shard ID differs from the native runtime ID",
                ));
            }
            if ids.insert(&view.id, &state.shard).is_some() {
                return Err(conflict(
                    "connected_shards",
                    "shards report duplicate native identities",
                ));
            }
        }

        let mut connected = true;
        self.status.send_modify(|status| {
            for (state, view) in states.iter().zip(peers) {
                let Some(shard) = status.update_shard(state) else {
                    connected = false;
                    continue;
                };
                shard.readiness.missing_shards = ids
                    .iter()
                    .filter(|(id, _)| !view.ready.contains(id.as_str()))
                    .map(|(_, &name)| name.clone())
                    .collect();
                connected &= shard.readiness.missing_shards.is_empty();
            }
        });
        Ok(connected)
    }
}

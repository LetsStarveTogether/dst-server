//! Native control and peer observations for all game processes in this room.
use super::*;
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
        let session = state
            .runtime
            .as_ref()
            .and_then(|runtime| runtime["session_id"].as_str())
            .filter(|session| !session.is_empty());
        if verify_snapshot || session.is_none() || session != state.session_id.as_deref() {
            let runtime = driver
                .read_until("runtime", json!({}), command_deadline())
                .await
                .map_err(|error| shard_check(name, "runtime", driver_error(error)))?;
            if runtime["session_id"].as_str().is_none_or(str::is_empty) {
                return Err(shard_check(
                    name,
                    "runtime",
                    Error::new(ErrorCode::Protocol, "runtime has no world session"),
                ));
            }
        }

        let peers = driver
            .read_until(
                "connected_shards",
                json!({"current_name":name}),
                command_deadline(),
            )
            .await
            .map_err(|error| shard_check(name, "connected_shards", driver_error(error)))?;
        let invalid = |message| {
            shard_check(
                name,
                "connected_shards",
                Error::new(ErrorCode::Protocol, message),
            )
        };
        let peers = peers
            .as_array()
            .ok_or_else(|| invalid("invalid native shard connections"))?;
        let mut current = peers.iter().filter(|peer| peer["is_current"] == true);
        let id = current
            .next()
            .filter(|peer| peer["name"] == name)
            .and_then(|peer| peer["id"].as_str())
            .filter(|id| !id.is_empty() && current.next().is_none())
            .ok_or_else(|| invalid("invalid current shard in native connections"))?;
        let ready = peers
            .iter()
            .filter(|peer| peer["ready"] == true)
            .filter_map(|peer| peer["id"].as_str().map(str::to_owned))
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
    pub async fn refresh_health(self: &Arc<Self>) -> Result<Value> {
        let started = Instant::now();
        let deadline = started + Duration::from_secs(5);
        let drivers = self.drivers();
        let checks = join_all(drivers.iter().map(|(name, driver)| async move {
            let health = driver
                .read_until("health", json!({}), deadline)
                .await
                .map_err(driver_error)?;
            if !control_ready(&health) {
                return Err(Error::new(
                    ErrorCode::NotReady,
                    "shard control is unhealthy",
                ));
            }
            let peer_deadline = deadline.min(Instant::now() + Duration::from_secs(4));
            let probe = ConnectionProbe::read(name, driver, false, peer_deadline).await;
            Ok((health, peer_deadline, probe))
        }))
        .await;

        let mut health = Vec::new();
        let mut failures = BTreeMap::new();
        let mut probes = Vec::new();
        let mut peer_deadline = started;
        for (shard, check) in drivers.keys().zip(checks) {
            match check {
                Ok((value, until, probe)) => {
                    health.push(ShardResult {
                        shard: shard.clone(),
                        result: Outcome::Success { value },
                    });
                    peer_deadline = peer_deadline.max(until);
                    probes.push(probe);
                }
                Err(error) => {
                    failures.insert(shard, error);
                }
            }
        }
        if health.is_empty() || !failures.is_empty() {
            let code = failures
                .values()
                .next()
                .map_or(ErrorCode::NotReady, |error| error.code);
            return Err(Error::new(code, "required shard health check failed")
                .with_details(json!({"command":"health", "shards":failures.keys().collect::<Vec<_>>(), "failures":failures})));
        }
        let probes = probes.into_iter().collect::<Result<Vec<_>>>()?;
        self.wait_for_connections(&drivers, peer_deadline, false, probes)
            .await?;
        value(health)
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
            let stable = drivers.values().zip(&probes).all(|(driver, probe)| {
                let state = driver.snapshot();
                state.ready && state.generation == probe.generation
            });
            let peers = probes
                .into_iter()
                .map(|probe| probe.peers)
                .collect::<Result<Vec<_>>>();
            match peers {
                Ok(peers) if stable && self.update_connections(drivers, &peers)? => return Ok(()),
                // Synchronizing snapshots can reload a shard during these reads.
                Err(error)
                    if error.code == ErrorCode::NotReady
                        || error.code == ErrorCode::Unknown && !stable => {}
                Err(error) => return Err(error),
                _ => {}
            }
            tokio::time::sleep_until(deadline.min(Instant::now() + Duration::from_millis(250)))
                .await;
            if Instant::now() >= deadline {
                let shards: Vec<_> = self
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
                .with_details(json!({"command":"connected_shards", "shards":shards})));
            }
            probes = ConnectionProbe::all(drivers, verify_snapshot, deadline).await?;
        }
    }

    fn update_connections(
        &self,
        drivers: &BTreeMap<String, Driver>,
        peers: &[ShardConnections],
    ) -> Result<bool> {
        let mut ids = BTreeMap::new();
        for (name, view) in drivers.keys().zip(peers) {
            if ids.insert(view.id.clone(), name.clone()).is_some() {
                return Err(shard_check(
                    name,
                    "connected_shards",
                    Error::new(
                        ErrorCode::Conflict,
                        "shards report duplicate native identities",
                    ),
                ));
            }
        }

        let mut connected = true;
        for ((name, driver), view) in drivers.iter().zip(peers) {
            let missing: Vec<_> = ids
                .iter()
                .filter(|(id, _)| !view.ready.contains(id.as_str()))
                .map(|(_, name)| name.clone())
                .collect();
            connected &= missing.is_empty();
            self.refresh_shard(&driver.snapshot());
            self.status.send_modify(|status| {
                if let Some(shard) = status.shards.iter_mut().find(|shard| &shard.name == name) {
                    shard.readiness.missing_shards = missing;
                }
            });
        }
        Ok(connected)
    }
}

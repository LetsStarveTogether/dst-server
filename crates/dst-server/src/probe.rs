//! Destructive integration checks restricted to explicitly marked disposable rooms.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
#[cfg(test)]
use std::fs;
use std::future::{Future, poll_fn};
use std::path::Path;
use std::task::Poll;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::FileType;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::oneshot,
    time::{Instant, sleep_until},
};

use crate::configuration::{self, Cluster};
use crate::process::{
    EventKind, GameProcess, ProcessOutput, StreamKind, native_message, sdk_frame_summary,
};
use crate::{
    driver::{
        ControlEvent, DriverControl, DriverOptions, Peer, Recording, RecoveryRequest, Runtime,
        protocol, shard_process,
    },
    files::{RoomLock, RoomReader},
    preloader,
    recovery::SavedRoom,
    saves::SnapshotPage,
};

struct Shard {
    name: String,
    process: GameProcess,
    output: ProcessOutput,
    nonce: String,
    generation: Option<u64>,
    ready: bool,
    native_ready: bool,
    ended: bool,
    shutdown_accepted: bool,
    recovery_record: Option<preloader::Receipt>,
    tail: VecDeque<String>,
}

struct Room {
    lock: RoomLock,
    shards: Vec<Shard>,
    cursor: usize,
    recovering: bool,
}

#[derive(Clone, Copy)]
enum PlayerProbe {
    Write(u32),
    Read,
}

enum Probe {
    Round(usize),
    Player(PlayerProbe),
    Recovery(BTreeMap<String, RecoveryRequest>),
}

async fn execute(
    (lock, cluster): (RoomLock, Cluster),
    executable: &Path,
    timeout: u64,
    probe: Probe,
    cancelled: impl Future<Output = ()>,
) -> Result<(Value, Vec<String>)> {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(timeout))
        .context("probe timeout is too large")?;
    let executable = executable
        .canonicalize()
        .context("resolve game executable")?;
    let context = match probe {
        Probe::Round(round) => format!("native probe round {round} failed"),
        Probe::Player(_) => "native player probe failed".into(),
        Probe::Recovery(_) => "native recovery probe failed".into(),
    };
    tokio::pin!(cancelled);
    ensure!(
        futures::poll!(&mut cancelled).is_pending(),
        "probe cancelled"
    );
    // Dropping the caller closes the channel. The task keeps the lock until all children exit.
    let (cancel, stopped) = oneshot::channel::<()>();
    let mut worker = tokio::spawn(async move {
        let mut room = Room {
            lock,
            shards: Vec::new(),
            cursor: 0,
            recovering: matches!(probe, Probe::Recovery(_)),
        };
        let result = tokio::select! {
            biased;
            _ = stopped => Err(anyhow::anyhow!("probe cancelled")),
            _ = sleep_until(deadline) => Err(anyhow::anyhow!("probe exceeded its total deadline")),
            result = async {
                let player = match probe {
                    Probe::Recovery(requests) => {
                        let report = room.recover(&cluster, &executable, requests).await?;
                        return Ok((report, Vec::new()));
                    }
                    Probe::Round(_) => None,
                    Probe::Player(mode) => Some(mode),
                };
                room.launch(&cluster, &executable, None)?;
                room.exercise(player).await
            } => result,
        };
        room.finish(result, &context).await
    });
    tokio::select! {
        result = &mut worker => result?,
        _ = &mut cancelled => {
            drop(cancel);
            worker.await??;
            bail!("probe cancelled")
        }
    }
}

/// Run native load, control, coordinated save, and graceful exit in one container.
/// Each round uses the preceding round's saves and fresh driver nonces.
pub async fn run(
    cluster: &Path,
    executable: &Path,
    timeout: u64,
    rounds: usize,
    cancelled: impl Future<Output = ()>,
) -> Result<Value> {
    ensure!(
        timeout > 0 && rounds > 0,
        "timeout and rounds must be positive"
    );
    let path = std::path::absolute(cluster)?;
    let path = path.to_str().context("cluster path must be valid UTF-8")?;
    let mut reports = Vec::new();
    let mut previous_sessions = None;
    tokio::pin!(cancelled);
    for round in 1..=rounds {
        let (report, sessions) = execute(
            disposable(cluster)?,
            executable,
            timeout,
            Probe::Round(round),
            &mut cancelled,
        )
        .await?;
        if let Some(previous) = &previous_sessions {
            ensure!(
                *previous == sessions,
                "room sessions changed during ordinary restart"
            );
        }
        previous_sessions = Some(sessions);
        reports.push(report);
    }
    Ok(
        json!({"cluster": path, "shard_count": previous_sessions.unwrap().len(),
        "rounds": reports, "passed": true}),
    )
}

/// Enumerate native snapshots before loading worlds, or apply exact catalog targets.
/// If a shard fails, changes to shards already processed cannot be undone.
pub async fn recovery(
    cluster: &Path,
    executable: &Path,
    timeout: u64,
    targets: Option<&SavedRoom>,
    cancelled: impl Future<Output = ()>,
) -> Result<Value> {
    ensure!(timeout > 0, "timeout must be positive");
    let (lock, cluster) = disposable(cluster)?;
    let requests = recovery_requests(&lock, &cluster, targets)?;
    execute(
        (lock, cluster),
        executable,
        timeout,
        Probe::Recovery(requests),
        cancelled,
    )
    .await
    .map(|(report, _)| report)
}

/// Write or inspect one synthetic player using the game's own session APIs.
/// This proves saved-player handling; it does not represent a connected client.
pub async fn player_fixture(
    cluster: &Path,
    executable: &Path,
    timeout: u64,
    health: Option<u32>,
    cancelled: impl Future<Output = ()>,
) -> Result<Value> {
    ensure!(
        timeout > 0 && health.is_none_or(|health| (1..=150).contains(&health)),
        "invalid timeout or Wilson health"
    );
    let mode = health.map_or(PlayerProbe::Read, PlayerProbe::Write);
    execute(
        disposable(cluster)?,
        executable,
        timeout,
        Probe::Player(mode),
        cancelled,
    )
    .await
    .map(|(report, _)| report)
}

fn disposable(path: &Path) -> Result<(RoomLock, Cluster)> {
    let reader = RoomReader::open(std::path::absolute(path)?)?;
    let marker = Path::new(".dst-rust-probe");
    let check_marker = |reader: &RoomReader| {
        ensure!(
            reader.entry_type(marker)? == Some(FileType::RegularFile),
            "probe requires a regular .dst-rust-probe marker in a disposable room"
        );
        Ok::<_, anyhow::Error>(())
    };
    check_marker(&reader)?;
    let lock = RoomLock::from_reader(reader)?;
    check_marker(&lock)?;
    let cluster = configuration::launch_topology(&lock)?;
    Ok((lock, cluster))
}

fn recovery_requests(
    lock: &RoomLock,
    cluster: &Cluster,
    targets: Option<&SavedRoom>,
) -> Result<BTreeMap<String, RecoveryRequest>> {
    let mut requests = BTreeMap::new();
    if let Some(targets) = targets {
        let expected: BTreeSet<_> = cluster
            .shards
            .iter()
            .map(|shard| shard.name.as_str())
            .collect();
        ensure!(
            expected == targets.keys().map(String::as_str).collect(),
            "recovery targets must contain exactly the configured shards"
        );
        for (name, target) in targets {
            let id = crate::recovery::require_target_file(
                lock.directory(),
                name,
                &target.session_id,
                &target.world_file,
                |path| crate::recovery::nonempty_world_file(lock, path),
            )?;
            ensure!(
                target.snapshot_id == id,
                "{name} recovery snapshot_id does not match its world file"
            );
            requests.insert(
                name.clone(),
                RecoveryRequest::Apply {
                    target: target.clone(),
                    original: None,
                },
            );
        }
    } else {
        for shard in &cluster.shards {
            requests.insert(
                shard.name.clone(),
                RecoveryRequest::Catalog { session_id: None },
            );
        }
    }
    Ok(requests)
}

impl Shard {
    async fn clean_exit(&self) -> Result<crate::process::ExitReport> {
        let exit = self.process.wait().await?;
        ensure!(
            exit.status.success()
                && !exit.forced
                && exit.output_drained
                && exit.protocol_error.is_none(),
            "{} did not exit cleanly: {exit:?}",
            self.name
        );
        Ok(exit)
    }
}

impl Room {
    async fn recover(
        &mut self,
        cluster: &Cluster,
        executable: &Path,
        requests: BTreeMap<String, RecoveryRequest>,
    ) -> Result<Value> {
        let mut records = BTreeMap::new();
        for (index, shard) in cluster.shards.iter().enumerate() {
            let request = &requests[&shard.name];
            self.launch(cluster, executable, Some((shard, request)))?;
            while !self.shards[index].ended {
                self.pump(true).await?;
            }
            let shard = &mut self.shards[index];
            let exit = shard.process.wait().await?;
            ensure!(
                preloader::exit_allows_receipt(&exit),
                "{} recovery process did not exit cleanly: {exit:?}",
                shard.name
            );
            let output = shard
                .recovery_record
                .take()
                .with_context(|| format!("{} recovery did not publish a result", shard.name))?
                .into_output(&shard.name)?;
            let mut record = match request {
                RecoveryRequest::Apply { target, .. } => {
                    let (actual, changed) = preloader::parse_applied(&shard.name, target, output)?;
                    let mut record = json!(actual);
                    record["event"] = json!(ControlEvent::RecoveryApplied);
                    record["changed"] = json!(changed);
                    record
                }
                RecoveryRequest::Catalog { .. } => {
                    let (catalog, has_more) =
                        preloader::parse_catalog(&self.lock, &shard.name, output)?;
                    let mut record = json!(catalog);
                    record["event"] = json!(ControlEvent::RecoveryCatalog);
                    record["has_more"] = json!(has_more);
                    record
                }
            };
            record["generation"] = json!(shard.generation);
            records.insert(shard.name.clone(), record);
        }
        Ok(json!({"passed": true, "worlds_loaded": false, "shards": records}))
    }

    async fn finish<T>(&self, result: Result<T>, context: &str) -> Result<T> {
        // Await every supervisor even when spawn, parsing, or another child failed.
        for shard in &self.shards {
            shard.process.request_kill();
        }
        let mut cleanup_errors = Vec::new();
        for shard in &self.shards {
            if let Err(error) = shard.process.wait().await {
                cleanup_errors.push(format!("{}: {error}", shard.name));
            }
        }
        let report = result.with_context(|| {
            format!(
                "{context}; cleanup errors: {cleanup_errors:?}\n{}",
                self.diagnostics()
            )
        })?;
        ensure!(
            cleanup_errors.is_empty(),
            "probe cleanup failed: {cleanup_errors:?}"
        );
        Ok(report)
    }

    fn launch(
        &mut self,
        cluster: &Cluster,
        executable: &Path,
        recovery: Option<(&configuration::Shard, &RecoveryRequest)>,
    ) -> Result<()> {
        let mut options = DriverOptions::default();
        let shards = if let Some((shard, request)) = recovery {
            options.recording = Recording::OFF;
            options.control = DriverControl::Recovery(request.clone());
            std::slice::from_ref(shard)
        } else {
            &cluster.shards
        };
        let nonce = options.save(&self.lock, shards.iter().map(|shard| shard.name.as_str()))?;
        for shard in shards {
            let spec = shard_process(
                &self.lock,
                cluster,
                executable,
                &shard.name,
                vec!["-skip_update_server_mods".into(), "-offline".into()],
            )?;
            let (process, output) =
                GameProcess::spawn(spec).with_context(|| format!("spawn {}", shard.name))?;
            self.shards.push(Shard {
                name: shard.name.clone(),
                process,
                output,
                nonce: nonce.clone(),
                generation: None,
                ready: false,
                native_ready: false,
                ended: false,
                shutdown_accepted: false,
                recovery_record: None,
                tail: VecDeque::new(),
            });
            crate::output::progress(format_args!(
                "probe: spawned {} pid={}",
                shard.name,
                self.shards.last().unwrap().process.pid()
            ));
        }
        Ok(())
    }

    async fn exercise(&mut self, player: Option<PlayerProbe>) -> Result<(Value, Vec<String>)> {
        while self
            .shards
            .iter()
            .any(|shard| !shard.ready || !shard.native_ready)
        {
            self.pump(false).await?;
        }
        crate::output::progress(format_args!(
            "probe: all {} worlds ready",
            self.shards.len()
        ));
        let mut sessions = Vec::new();
        let mut ids = BTreeSet::new();
        for index in 0..self.shards.len() {
            let runtime = self.runtime(index).await?;
            ensure!(
                runtime.is_master_shard == (index == 0),
                "incorrect master identity"
            );
            sessions.push(runtime.session_id);
            ensure!(
                ids.insert(runtime.shard_id),
                "native shard IDs are not unique"
            );
        }
        let connected = loop {
            let connected = self
                .rpc(
                    0,
                    "connected_shards",
                    json!({"current_name": self.shards[0].name}),
                )
                .await?;
            let (_, peers) = Peer::parse(&connected, &self.shards[0].name)
                .context("invalid native shard connections")?;
            if peers.len() == ids.len()
                && peers.iter().all(|peer| peer.ready && ids.contains(peer.id))
            {
                break json!(peers);
            }
            self.idle(Duration::from_millis(250)).await?;
        };
        let player = if let Some(mode) = player {
            self.player_step(mode).await?
        } else {
            Value::Null
        };
        let target = self.save(&sessions).await?;
        crate::output::progress(format_args!(
            "probe: waiting for coordinated snapshot {target}"
        ));
        let mut records = Vec::new();
        for (index, session) in sessions.iter().enumerate() {
            records.push(self.saved_shard(index, session, target).await?);
        }
        // Every shard owns a process; request native saving before waiting on any exit.
        for index in (0..self.shards.len()).rev() {
            let accepted = self
                .rpc(
                    index,
                    "execute_json",
                    json!({"source":"c_shutdown(); return true"}),
                )
                .await?;
            ensure!(accepted == true, "shutdown command was not accepted");
            self.shards[index].shutdown_accepted = true;
        }
        crate::output::progress(format_args!(
            "probe: graceful shutdown requested for all worlds"
        ));
        while self.shards.iter().any(|shard| !shard.ended) {
            self.pump(true).await?;
        }
        for (record, shard) in records.iter_mut().zip(&self.shards) {
            let exit = shard.clean_exit().await?;
            record["exit"] = json!({"code": exit.returncode(), "forced": exit.forced,
                "output_drained": exit.output_drained});
        }
        Ok((
            json!({"connected_shards": connected, "saved_snapshot": target, "shards": records,
            "synthetic_player": player}),
            sessions,
        ))
    }

    async fn runtime(&mut self, index: usize) -> Result<Runtime> {
        let reply = self.rpc(index, "runtime", json!({})).await?;
        Runtime::parse(&reply).context("invalid native runtime")
    }

    async fn save(&mut self, sessions: &[String]) -> Result<u64> {
        self.rpc(0, "pause", json!({"paused": false})).await?;
        // Synchronization can advance secondary snapshots. Keep the original session identities.
        let mut target = None;
        for (index, session) in sessions.iter().enumerate() {
            let runtime = self.runtime(index).await?;
            let snapshot =
                crate::saves::save_snapshot(&self.shards[index].name, session, &runtime, target)?;
            target.get_or_insert(snapshot);
        }
        let target = target.context("missing master snapshot")?;
        let args = json!({"session_id":sessions[0],"snapshot_id":target});
        ensure!(
            self.rpc(0, "save", args).await? == true,
            "save was not accepted"
        );
        Ok(target)
    }

    async fn saved_shard(&mut self, index: usize, session: &str, target: u64) -> Result<Value> {
        const LIMIT: u64 = 10;
        let (runtime, catalog) = loop {
            let runtime = self.runtime(index).await?;
            ensure!(
                runtime.session_id == session,
                "{} changed session during saving",
                self.shards[index].name
            );
            let catalog = self
                .rpc(index, "list_snapshots", json!({"limit": LIMIT}))
                .await?;
            let name = &self.shards[index].name;
            let catalog = SnapshotPage::parse(name, catalog, LIMIT, None)?;
            if runtime.snapshot > target
                && catalog.session_id == runtime.session_id
                && let Some(file) = catalog
                    .snapshots
                    .iter()
                    .find(|entry| entry.snapshot_id == target)
                    .and_then(|entry| entry.world_file.as_deref())
            {
                let (_, path) = crate::saves::snapshot_file(name, session, file)?;
                if crate::recovery::nonempty_world_file(&self.lock, &path) {
                    break (runtime, catalog);
                }
            }
            self.idle(Duration::from_millis(250)).await?;
        };
        let shard = &self.shards[index];
        Ok(
            json!({"name":shard.name,"pid":shard.process.pid(),"generation":shard.generation,
            "runtime":runtime,"catalog":catalog}),
        )
    }

    async fn player_step(&mut self, mode: PlayerProbe) -> Result<Value> {
        const USER: &str = "KU_1234567_";
        if let PlayerProbe::Write(health) = mode {
            let source = format!(
                "local p=SpawnPrefab('wilson');p.userid='{USER}';p.Physics:Teleport(4,0,5);p.components.health:SetCurrentHealth({health});p.components.hunger:SetCurrent(71);local item=SpawnPrefab('goldnugget');item.components.stackable:SetStackSize(7);p.components.inventory:GiveItem(item);SerializeUserSession(p,true);return true"
            );
            ensure!(
                self.rpc(0, "execute_json", json!({"source": source}))
                    .await?
                    == true,
                "synthetic player serialization failed"
            );
        }
        loop {
            let source = format!(
                "DST_RUST_PLAYER=nil;local f=TheNet:GetUserSessionFile(TheWorld.meta.session_identifier,'{USER}');if f==nil then return false end;TheNet:DeserializeUserSession(f,function(ok,s) if not ok or s==nil then DST_RUST_PLAYER={{error='unreadable'}};return end;local d,p=ParseUserSessionData(s);if d==nil or p=='' then DST_RUST_PLAYER={{error='invalid'}};return end;DST_RUST_PLAYER={{file=f,prefab=p,health=d.data.health.health,x=d.x,z=d.z,encoded=TheNet:GetDefaultEncodeUserPath()}} end);return true"
            );
            if self
                .rpc(0, "execute_json", json!({"source": source}))
                .await?
                == true
            {
                break;
            }
            self.idle(Duration::from_millis(100)).await?;
        }
        loop {
            let value = self
                .rpc(
                    0,
                    "execute_json",
                    json!({"source": "return DST_RUST_PLAYER"}),
                )
                .await?;
            if !value.is_null() {
                ensure!(
                    value.get("error").is_none()
                        && value["prefab"] == "wilson"
                        && value["health"].is_number()
                        && value["file"].is_string(),
                    "native player session could not be read: {value}"
                );
                if let PlayerProbe::Write(health) = mode {
                    ensure!(
                        value["health"] == health,
                        "serialized player health differs"
                    );
                }
                return Ok(value);
            }
            self.idle(Duration::from_millis(100)).await?;
        }
    }

    async fn idle(&mut self, duration: Duration) -> Result<()> {
        let delay = tokio::time::sleep(duration);
        tokio::pin!(delay);
        loop {
            tokio::select! {
                _ = &mut delay => return Ok(()),
                event = self.pump(false) => event?,
            }
        }
    }

    async fn rpc(&mut self, index: usize, method: &str, arguments: Value) -> Result<Value> {
        loop {
            let outcome = self.rpc_once(index, method, &arguments).await?;
            if let Some(result) = outcome {
                return Ok(result);
            }
            crate::output::progress(format_args!(
                "probe: {} native Lua busy before acceptance; retrying {method}",
                self.shards[index].name
            ));
            self.idle(Duration::from_millis(100)).await?;
        }
    }

    async fn rpc_once(
        &mut self,
        index: usize,
        method: &str,
        arguments: &Value,
    ) -> Result<Option<Value>> {
        use protocol::{Command, Rpc};
        let shard = &self.shards[index];
        let generation = shard.generation.context("missing probe generation")?;
        let (id, frame) = protocol::rpc_request(&shard.nonce, generation, method, arguments)?;
        shard.process.send(&frame).await?;
        let mut accepted = false;
        let mut result: Option<Result<Value>> = None;
        loop {
            let Some((source, reply)) = self.pump_reply(false).await? else {
                continue;
            };
            ensure!(source == index, "unexpected reply from another shard");
            let name = &self.shards[index].name;
            match reply {
                Command::Busy => {
                    ensure!(
                        !accepted && result.is_none(),
                        "{name} native busy cannot be attributed to an unaccepted command"
                    );
                    return Ok(None);
                }
                Command::Done => {
                    return result
                        .context("native command completed without a structured result")?
                        .map(Some);
                }
                Command::Rpc(received, mut record) => {
                    ensure!(received == generation, "{name} RPC generation mismatch");
                    ensure!(record["id"] == id, "{name} unexpected RPC response");
                    match protocol::rpc_reply(&mut record, accepted, result.is_some())? {
                        Rpc::Accepted => accepted = true,
                        Rpc::Success(data) => result = Some(Ok(data)),
                        Rpc::Failure(_, _) => {
                            result = Some(Err(anyhow::anyhow!("{name} {method} failed")))
                        }
                    }
                }
            }
        }
    }

    async fn pump(&mut self, allow_exit: bool) -> Result<()> {
        ensure!(
            self.pump_reply(allow_exit).await?.is_none(),
            "unexpected native reply"
        );
        Ok(())
    }

    async fn pump_reply(&mut self, allow_exit: bool) -> Result<Option<(usize, protocol::Command)>> {
        use protocol::{Lifecycle, Reply};
        let (index, event) = poll_fn(|cx| {
            for offset in 0..self.shards.len() {
                let index = (self.cursor + offset) % self.shards.len();
                if self.shards[index].ended {
                    continue;
                }
                let next = self.shards[index].output.next_event();
                tokio::pin!(next);
                if let Poll::Ready(event) = next.poll(cx) {
                    return Poll::Ready((index, event));
                }
            }
            Poll::Pending
        })
        .await;
        self.cursor = (index + 1) % self.shards.len();
        let shard = &mut self.shards[index];
        let Some(event) = event else {
            shard.ended = true;
            ensure!(
                allow_exit || shard.shutdown_accepted,
                "{} exited before the probe completed",
                shard.name
            );
            return Ok(None);
        };
        let line = match event.kind {
            EventKind::Line(line) => line,
            EventKind::Oversized { mandatory: true } => {
                bail!("{} {:?} exceeded the line limit", shard.name, event.stream)
            }
            EventKind::Oversized { mandatory: false } => return Ok(None),
            EventKind::ReadError(error) => bail!("{} {:?}: {error}", shard.name, event.stream),
        };
        if shard.tail.len() == 16 {
            shard.tail.pop_front();
        }
        let diagnostic = sdk_frame_summary(&line)
            .unwrap_or_else(|| String::from_utf8_lossy(&line).chars().take(1024).collect());
        shard
            .tail
            .push_back(format!("{:?}: {diagnostic}", event.stream));
        match event.stream {
            StreamKind::Lifecycle => {
                let event = protocol::parse_lifecycle(native_message(&line))?;
                ensure!(
                    !self.recovering || matches!(event, Lifecycle::Other(_)),
                    "{} native world loaded or saved during recovery",
                    shard.name
                );
                if matches!(event, Lifecycle::Ready(_) | Lifecycle::Session(_)) {
                    shard.native_ready = true;
                }
            }
            StreamKind::Reply => match protocol::reply(&line, &shard.nonce)? {
                Reply::Bootstrap(generation, health) => {
                    verify_generation(shard, generation, true)?;
                    if let Some(health) = health {
                        ensure!(
                            !self.recovering,
                            "{} driver became ready during recovery",
                            shard.name
                        );
                        ensure!(
                            health.control_ready,
                            "{} native control did not initialize",
                            shard.name
                        );
                        shard.ready = true;
                    }
                }
                Reply::Failed(_, error) => return Err(error.into()),
                Reply::Control(generation, record) => {
                    handle_control_frame(shard, generation, record, self.recovering)?;
                }
                Reply::Command(reply) => return Ok(Some((index, reply))),
                Reply::Other => {}
            },
            StreamKind::Stdout | StreamKind::Stderr => {}
        }
        Ok(None)
    }

    fn diagnostics(&self) -> String {
        self.shards
            .iter()
            .map(|shard| {
                format!(
                    "{} recent output:\n{}",
                    shard.name,
                    shard.tail.iter().cloned().collect::<Vec<_>>().join("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn verify_generation(shard: &mut Shard, generation: u64, allow_initial: bool) -> Result<()> {
    if allow_initial {
        shard.generation.get_or_insert(generation);
    }
    ensure!(
        shard.generation == Some(generation),
        "{} mandatory frame generation mismatch",
        shard.name
    );
    Ok(())
}

fn handle_control_frame(
    shard: &mut Shard,
    generation: u64,
    record: Value,
    recovering: bool,
) -> Result<()> {
    // The native load observer runs before the gameplay driver's ready announcement.
    let event = ControlEvent::deserialize(&record["event"])?;
    let load = matches!(
        event,
        ControlEvent::WorldLoadStarted
            | ControlEvent::WorldLoadDecoded
            | ControlEvent::WorldLoadFailed
    );
    verify_generation(shard, generation, recovering || load)?;
    if recovering {
        ensure!(
            shard.recovery_record.is_none(),
            "{} recovery published multiple results",
            shard.name
        );
        shard.recovery_record = Some(
            preloader::Receipt::parse(event, &record)
                .with_context(|| format!("{} invalid recovery receipt", shard.name))?,
        );
    } else {
        ensure!(
            event != ControlEvent::RecoveryFailed,
            "{} native recovery failed",
            shard.name
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::SavedShard;
    use crate::test_support::{wait_for, write_executable};
    use std::future::pending;

    #[tokio::test]
    async fn recovery_checks_each_native_exit_and_receipt_before_launching_the_next_shard() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".dst-rust-probe"), "").unwrap();
        fs::write(
            root.join("cluster.ini"),
            "[SHARD]\nshard_enabled=true\ncluster_key=fixture\nmaster_ip=127.0.0.1\n",
        )
        .unwrap();
        let mut targets = BTreeMap::new();
        for (id, name) in [(1, "Master"), (2, "Caves")] {
            let shard = root.join(name);
            let session = format!("S_{name}");
            let file = format!("session/{session}/0000000001");
            let world = shard.join("save").join(&file);
            fs::create_dir_all(world.parent().unwrap()).unwrap();
            fs::write(world, "world").unwrap();
            fs::write(
                shard.join("save/shardindex"),
                format!(r#"return {{session_id="{session}",server={{}}}}"#),
            )
            .unwrap();
            fs::write(
                shard.join("server.ini"),
                format!(
                    "[SHARD]\nis_master={}\nid={id}\nname={name}\n[NETWORK]\nserver_port=1100{id}\n[STEAM]\nmaster_server_port=2800{id}\n",
                    id == 1
                ),
            )
            .unwrap();
            targets.insert(
                name.into(),
                SavedShard {
                    session_id: session,
                    snapshot_id: 1,
                    world_file: file,
                },
            );
        }
        let game = root.join("game");
        write_executable(
            &game,
            r#"#!/usr/bin/env python3
import json, os, pathlib, resource, signal, sys
root = pathlib.Path(sys.argv[sys.argv.index('-persistent_storage_root') + 1])
name = sys.argv[sys.argv.index('-shard') + 1]
with (root / 'calls').open('a') as calls: calls.write(name + '\n')
driver = json.loads((root / name / 'dst_server_driver.json').read_text())['driver']
assert driver['control']['recovery'] == dict(mode='apply', session_id='S_' + name,
    snapshot_id=1, world_file=f'session/S_{name}/0000000001')
fault = (root / 'fault').read_text() if name == 'Master' else ''
if fault == 'missing': sys.exit(0)
record = dict(driver['control']['recovery'], nonce=driver['nonce'], generation=1,
              event='recovery_applied', changed=True)
if fault == 'wrong': record['snapshot_id'] += 1
if fault == 'generation': record['generation'] = 2**53
os.write(4, ('DST_CONTROL|' + json.dumps(record) + '\n').encode())
if fault == 'loaded': os.write(5, b'DST_SessionId|S_Master\n')
if fault == 'saved': os.write(5, b'DST_Saved|0000000002\n')
if fault == 'session': os.write(5, b'DST_SessionId|' + b'x' * 129 + b'\n')
if fault == 'lifecycle': os.write(5, b'DST_SessionId|\xff\n')
if fault == 'control': os.write(4, b'DST_CONTROL|{"private":"\xff"}\n')
if fault == 'exit': sys.exit(1)
if fault == 'segv':
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    signal.raise_signal(signal.SIGSEGV)
os.write(5, b'DST_Master_ReadyX\nDST_SavedX\n')
os.write(4, b'DST_OTEL|\xff\n')
"#,
        );
        let calls = root.join("calls");
        for (fault, expected) in [
            ("exit", "did not exit cleanly"),
            ("missing", "did not publish a result"),
            ("wrong", "applied the wrong target"),
            ("loaded", "native world loaded"),
            ("saved", "saved during recovery"),
            ("session", "invalid native session"),
            ("lifecycle", "invalid lifecycle UTF-8"),
            ("control", "malformed mandatory JSON"),
            ("generation", "invalid control generation"),
        ] {
            fs::write(root.join("fault"), fault).unwrap();
            fs::write(&calls, "").unwrap();
            let error = recovery(root, &game, 5, Some(&targets), pending())
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert_eq!(fs::read_to_string(&calls).unwrap(), "Master\n", "{fault}");
        }
        fs::write(root.join("fault"), "segv").unwrap();
        fs::write(&calls, "").unwrap();
        let caves = targets.remove("Caves").unwrap();
        assert!(
            recovery(root, &game, 5, Some(&targets), pending())
                .await
                .is_err()
        );
        for (session, snapshot, file) in [
            ("S_Caves", 2, caves.world_file.as_str()),
            ("S_Caves", 0, caves.world_file.as_str()),
            ("S_Caves", 1, "../Master/save/session/S_Master/0000000001"),
            ("S_Caves", 1, ""),
            ("S_Master", 1, caves.world_file.as_str()),
            ("", 1, caves.world_file.as_str()),
        ] {
            targets.insert(
                "Caves".into(),
                SavedShard {
                    session_id: session.into(),
                    snapshot_id: snapshot,
                    world_file: file.into(),
                },
            );
            assert!(
                recovery(root, &game, 5, Some(&targets), pending())
                    .await
                    .is_err()
            );
        }
        let world = root.join("Caves/save").join(&caves.world_file);
        targets.insert("Caves".into(), caves);
        fs::write(&world, []).unwrap();
        assert!(
            recovery(root, &game, 5, Some(&targets), pending())
                .await
                .is_err()
        );
        assert!(fs::read(&calls).unwrap().is_empty());

        fs::write(world, "world").unwrap();
        let report = recovery(root, &game, 5, Some(&targets), pending())
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(calls).unwrap(), "Master\nCaves\n");
        assert_eq!(report["shards"]["Caves"]["session_id"], "S_Caves");
    }

    fn single_shard() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("cluster.ini"),
            "[SHARD]\nshard_enabled=false\n",
        )
        .unwrap();
        fs::create_dir(dir.path().join("Surface")).unwrap();
        fs::write(
            dir.path().join("Surface/server.ini"),
            "[NETWORK]\nserver_port=11000\n",
        )
        .unwrap();
        dir
    }

    #[tokio::test]
    async fn recovery_probe_only_reports_verified_catalog_entries() {
        let dir = single_shard();
        let root = dir.path();
        fs::write(root.join(".dst-rust-probe"), "").unwrap();
        let save = root.join("Surface/save");
        fs::create_dir_all(save.join("session/SESSION")).unwrap();
        fs::write(
            save.join("shardindex"),
            r#"return {session_id="SESSION",server={}}"#,
        )
        .unwrap();
        let file = "session/SESSION/0000000003";
        fs::write(save.join(file), "world").unwrap();
        let game = root.join("game");
        write_executable(
            &game,
            r#"#!/usr/bin/env python3
import json, os, pathlib
driver = json.loads(pathlib.Path("Surface/dst_server_driver.json").read_text())["driver"]
assert driver["control"]["recovery"] == {"mode":"catalog"}
record = json.loads(pathlib.Path("catalog").read_text())
record.update(nonce=driver["nonce"], generation=1)
os.write(4, ("DST_CONTROL|" + json.dumps(record) + "\n").encode())
"#,
        );
        let latest = json!({"snapshot_id":3, "world_file":file});
        let mut record = json!({
            "event":"recovery_catalog", "session_id":"SESSION", "latest_world_file":file,
            "has_more":true,
        });
        for (snapshots, reason) in [
            (json!([]), "missing_latest"),
            (json!([latest, latest]), "invalid_catalog"),
            (json!([latest, {"snapshot_id":2}]), "invalid_catalog"),
            (
                json!([latest, {"snapshot_id":2, "world_file":"session/OTHER/0000000002"}]),
                "invalid_path",
            ),
        ] {
            record["snapshots"] = snapshots;
            fs::write(root.join("catalog"), record.to_string()).unwrap();
            let error = recovery(root, &game, 5, None, pending()).await.unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<crate::model::Error>()
                    .unwrap()
                    .details()["reason"],
                reason
            );
        }
        record["snapshots"] = json!([
            {"snapshot_id":1, "world_file":null},
            {"snapshot_id":2, "world_file":"session/SESSION/0000000002"},
            latest
        ]);
        fs::write(root.join("catalog"), record.to_string()).unwrap();
        let report = recovery(root, &game, 5, None, pending()).await.unwrap();
        record["generation"] = json!(1);
        record["snapshots"][1]["world_file"] = Value::Null;
        assert_eq!(report["shards"]["Surface"], record);
    }

    #[tokio::test]
    async fn probe_requires_one_result_and_a_native_completion_before_using_the_data() {
        let dir = single_shard();
        let root = dir.path();
        fs::write(root.join(".dst-rust-probe"), "").unwrap();
        let game = root.join("game");
        write_executable(
            &game,
            r#"#!/usr/bin/env python3
import json, os, pathlib
fault = pathlib.Path('fault').read_text()
nonce = json.loads(pathlib.Path('Surface/dst_server_driver.json').read_text())['driver']['nonce']
def send(prefix, **record):
    os.write(4, (prefix + '|' + json.dumps(dict(record, nonce=nonce)) + '\n').encode())
send('DST_CONTROL', generation=1, event='world_load_started')
send('DST_DRIVER', health=dict(generation=1, control_ready=True))
os.write(5, b'DST_Master_Ready|ok\n')
request = json.loads(os.read(3, 4096).removeprefix(b'DST_RPC|'))
def reply(**fields):
    send('DST_RPC', generation=1, id=request['id'], **fields)
if fault == 'busy':
    reply(accepted=True)
    os.write(4, b'DST_LuaBusy\n')
if fault == 'duplicate': reply(result=dict(ok=False, error='lua_error'))
reply(result=dict(ok=True) if fault == 'missing' else dict(ok=True, data=None))
if fault == 'late': reply(accepted=True)
if fault != 'exit': os.write(4, b'DST_RemoteCommandDone\n')
"#,
        );
        for (fault, expected) in [
            ("busy", "native busy"),
            ("duplicate", "duplicate RPC result"),
            ("late", "invalid RPC acceptance"),
            ("missing", "invalid RPC result"),
            ("exit", "exited before the probe completed"),
            // Explicit null reaches runtime validation.
            ("null", "invalid native runtime"),
        ] {
            fs::write(root.join("fault"), fault).unwrap();
            let error = run(root, &game, 3, 1, pending()).await.unwrap_err();
            assert!(
                format!("{error:#}").contains(expected),
                "{fault}: {error:#}"
            );
        }
    }

    #[tokio::test]
    async fn probe_inputs_are_validated_for_the_entire_room_before_launch() {
        let dir = single_shard();
        let cluster = configuration::discover(dir.path()).unwrap();
        assert!(disposable(dir.path()).is_err());
        assert!(!dir.path().join(crate::files::ROOM_LOCK_FILE).exists());
        fs::write(dir.path().join(".dst-rust-probe"), "disposable").unwrap();
        assert!(disposable(dir.path()).is_ok());
        for result in [
            run(dir.path(), Path::new("/bin/true"), u64::MAX, 1, pending()).await,
            recovery(
                dir.path(),
                Path::new("/bin/true"),
                u64::MAX,
                None,
                pending(),
            )
            .await,
            player_fixture(
                dir.path(),
                Path::new("/bin/true"),
                u64::MAX,
                None,
                pending(),
            )
            .await,
        ] {
            assert!(result.unwrap_err().to_string().contains("timeout"));
        }
        let game = dir.path().join("probe-game");
        let pid = game.with_extension("pid");
        write_executable(&game, "#!/bin/sh\necho $$ > \"$0.pid\"\nexec sleep 30\n");
        let started = || fs::metadata(&pid).is_ok_and(|file| file.len() > 0);
        let error = run(dir.path(), &game, 10, 1, wait_for(started))
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("probe cancelled"));
        let child = fs::read_to_string(&pid).unwrap();
        assert!(!Path::new("/proc").join(child.trim()).exists());
        assert!(RoomLock::try_acquire(dir.path()).is_ok());
        fs::remove_file(&pid).unwrap();
        let mut probe = Box::pin(run(dir.path(), &game, 10, 1, pending()));
        tokio::select! {
            result = &mut probe => panic!("probe stopped before cancellation: {result:?}"),
            _ = wait_for(started) => {}
        }
        let child = fs::read_to_string(pid).unwrap();
        drop(probe);
        assert!(RoomLock::try_acquire(dir.path()).is_err());
        wait_for(|| {
            let Ok(_lock) = RoomLock::try_acquire(dir.path()) else {
                return false;
            };
            assert!(!Path::new("/proc").join(child.trim()).exists());
            true
        })
        .await;
        write_executable(
            &game,
            "#!/bin/sh\nprintf '%s\\n' 'DST_RPC|{\"nonce\":\"private-marker\"}' >&4\n",
        );
        let error = run(dir.path(), &game, 3, 1, pending()).await.unwrap_err();
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains("SDK RPC frame ("));
        assert!(diagnostic.contains("nonce mismatch"));
        assert!(!diagnostic.contains("private-marker"));
        let mut targets = BTreeMap::from([(
            "Surface".to_owned(),
            SavedShard {
                session_id: "SESSION".into(),
                snapshot_id: 2,
                world_file: "session/SESSION/0000000002".into(),
            },
        )]);
        let lock = RoomLock::try_acquire(dir.path()).unwrap();
        let world = dir.path().join("Surface/save/session/SESSION/0000000002");
        fs::create_dir_all(world.parent().unwrap()).unwrap();
        fs::write(&world, []).unwrap();
        assert!(recovery_requests(&lock, &cluster, Some(&targets)).is_err());
        fs::write(&world, b"world").unwrap();
        assert!(recovery_requests(&lock, &cluster, Some(&targets)).is_ok());
        targets.get_mut("Surface").unwrap().snapshot_id = 0;
        assert!(recovery_requests(&lock, &cluster, Some(&targets)).is_err());
        targets.get_mut("Surface").unwrap().snapshot_id = 2;
        targets.insert("Unexpected".to_owned(), targets["Surface"].clone());
        assert!(recovery_requests(&lock, &cluster, Some(&targets)).is_err());
    }
}

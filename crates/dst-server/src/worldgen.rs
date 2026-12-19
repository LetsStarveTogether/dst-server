//! Generate worlds with the dedicated server or the stock Rust generator.
pub use dst_worldgen::vanilla;

mod attempts;
pub use attempts::{GenerationRejection, NativeAttempts};
mod delivery;
mod generate;
use delivery::{GenerationOutput, check_destinations};
pub(crate) use generate::WorldSource;
mod inputs;
pub use inputs::{VanillaOptions, VanillaRoom, VanillaShard, read_vanilla_room};
mod mods;
mod prepare;
mod sample;
#[cfg(test)]
mod tests;
mod vanilla_room;
pub(crate) use vanilla_room::{check_regeneration, search_shard};

use crate::{
    driver::{DriverOptions, Recording},
    maps::{GeneratedShard, Generation},
    model::{self, Error, ErrorCode, Outcome, StopResult},
    room::Room,
    rpc::EventHub,
    saves::{self, SnapshotRef},
};
use anyhow::{Context, Result, anyhow, ensure};
use dst_worldgen::{MapFields, MapStage};
use prepare::FrozenSource;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::time::{Instant, sleep_until};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

/// Final site positions and the two lunar bridges for the default surface.
pub fn surface_sites(seed: u32, check: impl Fn() -> Result<()>) -> Result<serde_json::Value> {
    let story = vanilla::story::surface_story(seed)?;
    let connected = story.connect_regions_checked(&check)?;
    Ok(serde_json::json!({
        "seed": seed, "bridges": connected.bridges, "sites": connected.surface_sites_checked(&check)?,
    }))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum NativeStage {
    #[default]
    AtGeneration,
    AfterStartup,
}

#[derive(Clone)]
struct NativeJob {
    source: PathBuf,
    install: PathBuf,
    seeds: BTreeMap<String, u32>,
    stage: NativeStage,
    timeout: Duration,
    snapshots: Option<PathBuf>,
    playable: Option<PathBuf>,
}

#[derive(Default)]
struct SharedSource(tokio::sync::Mutex<Option<Arc<FrozenSource>>>);

impl SharedSource {
    async fn prepare(
        &self,
        job: &NativeJob,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<Arc<FrozenSource>> {
        // Only waiters can give up immediately. The owner must reap the updater before unlocking.
        let mut cached = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(anyhow!("native generation cancelled")),
            () = sleep_until(deadline) => return Err(timed_out().into()),
            cached = self.0.lock() => cached,
        };
        check(cancel, deadline)?;
        if let Some(source) = &*cached {
            return Ok(source.clone());
        }
        let job = job.clone();
        let source = tokio::task::spawn_blocking(move || prepare::freeze(&job)).await??;
        check(cancel, deadline)?;
        mods::prepare(&source, cancel, deadline).await?;
        let source = Arc::new(source);
        *cached = Some(source.clone());
        Ok(source)
    }
}

async fn run(
    job: NativeJob,
    fields: MapFields,
    cancel: CancellationToken,
    shared: Arc<SharedSource>,
) -> Result<Generation> {
    let deadline = Instant::now()
        .checked_add(job.timeout)
        .context("invalid native generation timeout")?;
    let frozen = shared.prepare(&job, &cancel, deadline).await?;
    check(&cancel, deadline)?;
    let input = job.clone();
    let source = frozen.clone();
    let (private_room, prepared) =
        tokio::task::spawn_blocking(move || prepare::prepare(&source, &input)).await??;
    check(&cancel, deadline)?;
    let logs = attempts::logs(&prepared.cluster, &frozen.build);
    let result = run_room(job, fields, cancel, frozen, prepared, deadline).await;
    let mut observed = attempts::read(logs).await;
    drop(private_room);
    let mut result = result.map_err(|error| attempts::failure(error, &observed))?;
    for (name, shard) in &mut result.shards {
        shard.attempts = observed.remove(name).flatten().map(|a| a.counts);
    }
    Ok(result)
}

async fn run_room(
    job: NativeJob,
    fields: MapFields,
    cancel: CancellationToken,
    frozen: Arc<FrozenSource>,
    mut prepared: prepare::Prepared,
    deadline: Instant,
) -> Result<Generation> {
    let name = prepared.cluster.master().name.clone();
    let options = DriverOptions {
        recording: Recording::OFF,
        extra_args: vec![
            "-offline".into(),
            "-bind_ip".into(),
            "127.0.0.1".into(),
            "-skip_update_server_mods".into(),
        ],
        ..Default::default()
    };
    let mut room = Room::open(
        &prepared.cluster.directory,
        &prepared.executables[&name],
        options,
        EventHub::default(),
        Default::default(),
    )
    .await?;
    let executables = std::mem::take(&mut prepared.executables);
    let capture = job.stage == NativeStage::AtGeneration;
    Arc::get_mut(&mut room)
        .context("unexpected shared generation room")?
        .set_generation_installations(executables, capture);
    prepared.ports.sockets.clear();
    let early = capture && job.playable.is_none();
    let copies = TaskTracker::new();
    let sample = sample::take(&room, &prepared, &job, &fields, deadline, &copies);
    let outcome = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(anyhow!("native generation cancelled")),
        () = sleep_until(deadline) => Err(Error::new(
            ErrorCode::Timeout, format!("native generation timed out while waiting for {:?}", job.stage)
        ).into()),
        result = sample => result,
    };
    copies.close();
    let outcome = outcome.map_err(|mut error| {
        for (name, state) in room.driver_states() {
            if let Some(failure) = state.load_failure {
                error = error.context(format!("{name} load failed: {failure:?}"));
            }
            if let Some(failure) = state.failure {
                error = error.context(format!("{name}: {failure}"));
            }
            if let Some(code) = state.exit.and_then(|exit| exit.returncode) {
                error = error.context(if code < 0 {
                    format!("{name} terminated by signal {}", -code)
                } else {
                    format!("{name} exited with code {code}")
                });
            }
        }
        error.context(format!("sample {:?}", job.stage))
    });
    // Dropping a blocking task's handle does not stop it touching the private room.
    let stop = room.stop_priority(early || outcome.is_err(), None);
    let (stop, ()) = tokio::join!(stop, copies.wait());
    let samples = finish_room(outcome, stop)?;
    prepared.ports = Default::default();
    let check = move || check(&cancel, deadline);
    check()?;
    let samples = samples.decode(&fields, check.clone()).await?;
    let mut shards = BTreeMap::new();
    for (name, mut map) in samples {
        map.origin.stage = if capture {
            MapStage::AtGeneration
        } else {
            MapStage::AfterStartup
        };
        map.origin
            .build_version
            .get_or_insert_with(|| frozen.build.clone());
        let shard = GeneratedShard {
            map: map.into(),
            requested_seed: job.seeds.get(&name).copied(),
            attempts: None,
            playable_snapshot: None,
            placements: None,
            swaps: None,
        };
        shards.insert(name, shard);
    }
    let result = Generation { shards };
    check()?;
    if job.snapshots.is_none() && job.playable.is_none() {
        return Ok(result);
    }
    tokio::task::spawn_blocking(move || publish(&job, &prepared, &frozen, result, check)).await?
}

fn publish(
    job: &NativeJob,
    prepared: &prepare::Prepared,
    frozen: &FrozenSource,
    mut result: Generation,
    check: impl Fn() -> Result<()>,
) -> Result<Generation> {
    let playable = job
        .playable
        .as_deref()
        .map(|path| prepare::stage_room(prepared, frozen, path, &check))
        .transpose()?;
    if let Some(output) = &playable {
        for (name, shard) in &mut result.shards {
            check()?;
            let session = saves::read_indexed_session(&output.reader, name)?
                .with_context(|| format!("stopped shard {name} has no session"))?;
            ensure!(
                shard.map.origin.session.as_ref() == Some(&session),
                "world session changed on shard {name} after sampling"
            );
            let directory = Path::new(name).join("save/session").join(&session);
            let latest = SnapshotRef {
                shard: name.clone(),
                session,
                snapshot_id: saves::latest_world(&output.reader, &directory)?,
            };
            latest.check_generated(&output.reader)?;
            shard.playable_snapshot = Some(latest);
        }
    }
    if job.snapshots.is_some() {
        check()?;
        prepared
            .selected
            .as_ref()
            .context("missing selected snapshots")?
            .publish()?;
    }
    if let Some(output) = playable {
        check()?;
        output.publish()?;
    }
    Ok(result)
}

fn finish_room<T>(sample: Result<T>, stop: model::Result<StopResult>) -> Result<T> {
    let stop = stop.and_then(|stop| {
        for shard in &stop.shards {
            if !matches!(&shard.result, Outcome::Success { value }
                if value.output_drained && (stop.force_requested || value.is_clean()))
            {
                return Err(Error::new(
                    ErrorCode::PartialFailure,
                    format!(
                        "unclean shutdown of generated shard {}: {:?}",
                        shard.shard, shard.result
                    ),
                )
                .with_context(model::ErrorContext::Stopped(Box::new(stop))));
            }
        }
        Ok(stop)
    });
    let (sample, stop) = match (sample, stop) {
        (sample, Ok(stop)) => (sample?, stop),
        (Ok(_), Err(error)) => {
            return Err(error.with_cleanup_failure()).context("stop generation room");
        }
        (Err(error), Err(cleanup)) => {
            let mut failure = attempts::report(
                error.context(format!("reap failed native generation room: {cleanup}")),
            );
            failure.context = model::ErrorContext::Local(Box::new(model::LocalDiagnostic::Reap {
                cause: failure.context,
                reap: cleanup,
            }));
            return Err(failure.with_cleanup_failure().into());
        }
    };
    for shard in stop.shards {
        if let Outcome::Success { value } = shard.result
            && let Some(error) = value.protocol_error
        {
            return Err(Error::new(
                ErrorCode::Protocol,
                format!("generated shard {}: {error}", shard.shard),
            )
            .into());
        }
    }
    Ok(sample)
}

fn timed_out() -> Error {
    Error::new(ErrorCode::Timeout, "native generation timed out")
}

fn check(cancel: &CancellationToken, deadline: Instant) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "native generation cancelled");
    remaining(deadline).map(drop)
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| timed_out().into())
}

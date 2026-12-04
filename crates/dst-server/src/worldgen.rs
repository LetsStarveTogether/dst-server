//! Generate worlds with the dedicated server or the stock Rust generator.
pub use dst_worldgen::vanilla;

mod attempts;
pub use attempts::NativeAttempts;
mod delivery;
pub use delivery::{GenerationOutput, deliver_room, deliver_surface};
mod inputs;
pub use inputs::{
    VanillaOptions, VanillaRoom, VanillaShard, VanillaSurface, read_vanilla_room,
    read_vanilla_surface,
};
mod mods;
mod prepare;
mod sample;
mod vanilla_room;
pub use vanilla_room::{VanillaGeneration, VanillaShardMap, generate_surface, generate_vanilla};
#[cfg(test)]
mod tests;

use crate::{
    driver::{DriverOptions, TelemetryProfile},
    files::RoomReader,
    maps::{self, SavedMap, SnapshotRef},
    model::Outcome,
    room::Room,
    rpc::EventHub,
    saves,
};
use anyhow::{Context, Result, anyhow, ensure};
use dst_worldgen::{MapFields, MapStage, MapView};
pub(crate) use prepare::FrozenSource;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

/// Final site positions and the two lunar bridges for a standard small surface without roads.
pub fn surface_sites(seed: u32) -> Result<serde_json::Value> {
    let story = vanilla::story::surface_story(seed)?;
    let connected = story.connect_regions()?;
    Ok(serde_json::json!({
        "seed": seed, "bridges": connected.bridges, "sites": connected.surface_sites(),
    }))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum NativeStage {
    AtGeneration,
    #[default]
    AfterStartup,
}

#[derive(Clone, Debug)]
pub struct NativeJob {
    /// Native room configuration and prepared Mods. Progress and credentials are excluded.
    pub source: PathBuf,
    /// Dedicated server installation containing bin64, data/databundles and version.txt.
    pub install: PathBuf,
    pub seeds: BTreeMap<String, u32>,
    pub stage: NativeStage,
    pub timeout: Duration,
    /// Publish the selected original world files and available metadata in a new directory.
    pub snapshots: Option<PathBuf>,
    /// Publish the stopped, playable room in a new directory.
    pub playable: Option<PathBuf>,
}

impl NativeJob {
    pub fn new(source: impl Into<PathBuf>, install: impl Into<PathBuf>) -> Self {
        Self {
            source: source.into(),
            install: install.into(),
            seeds: BTreeMap::new(),
            stage: NativeStage::default(),
            timeout: Duration::from_secs(15 * 60),
            snapshots: None,
            playable: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct NativeGeneration {
    pub shards: BTreeMap<String, NativeShard>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NativeShard {
    pub map: MapView,
    #[serde(flatten)]
    pub capture: NativeCapture,
}

#[derive(Clone, Debug, Serialize)]
pub struct NativeCapture {
    /// Observed native generation messages, when available in the shard log.
    pub attempts: Option<NativeAttempts>,
    /// Latest world file in the shard's indexed session after its graceful shutdown.
    pub playable_snapshot: Option<SnapshotRef>,
}

pub async fn generate(job: &NativeJob, fields: MapFields) -> Result<NativeGeneration> {
    generate_cancellable(job, fields, CancellationToken::new()).await
}

pub(crate) async fn generate_cancellable(
    job: &NativeJob,
    fields: MapFields,
    cancel: CancellationToken,
) -> Result<NativeGeneration> {
    let deadline = Instant::now()
        .checked_add(job.timeout)
        .context("invalid native generation timeout")?;
    let source = prepare_source(job, cancel.clone()).await?;
    let mut job = job.clone();
    job.timeout = remaining(deadline)?;
    generate_prepared(&job, fields, cancel, source).await
}

pub(crate) async fn prepare_source(
    job: &NativeJob,
    cancel: CancellationToken,
) -> Result<Arc<FrozenSource>> {
    let cancelled = cancel.child_token();
    let guard = cancelled.clone().drop_guard();
    let job = job.clone();
    let result = tokio::spawn(async move {
        let deadline = Instant::now()
            .checked_add(job.timeout)
            .context("invalid native source timeout")?;
        ensure!(
            !cancelled.is_cancelled(),
            "native source preparation cancelled"
        );
        let source = tokio::task::spawn_blocking(move || prepare::freeze(&job)).await??;
        ensure!(
            !cancelled.is_cancelled() && Instant::now() < deadline,
            "native source preparation interrupted"
        );
        mods::prepare(&source, &cancelled, deadline).await?;
        Ok(Arc::new(source))
    })
    .await
    .context("native source preparation worker stopped")?;
    guard.disarm();
    result
}

pub(crate) async fn generate_prepared(
    job: &NativeJob,
    fields: MapFields,
    cancel: CancellationToken,
    source: Arc<FrozenSource>,
) -> Result<NativeGeneration> {
    let cancelled = cancel.child_token();
    let guard = cancelled.clone().drop_guard();
    let job = job.clone();
    let result = tokio::spawn(async move { run(job, fields, cancelled, source).await })
        .await
        .context("native world generation worker stopped")?;
    guard.disarm();
    result
}

async fn run(
    job: NativeJob,
    fields: MapFields,
    cancel: CancellationToken,
    frozen: Arc<FrozenSource>,
) -> Result<NativeGeneration> {
    ensure!(
        !job.timeout.is_zero(),
        "native generation timeout must be positive"
    );
    let deadline = Instant::now()
        .checked_add(job.timeout)
        .context("invalid native generation timeout")?;
    delivery::check_destinations(job.snapshots.as_deref(), job.playable.as_deref())?;
    ensure!(!cancel.is_cancelled(), "native generation cancelled");
    let input = job.clone();
    let source = frozen.clone();
    let (private_room, prepared) =
        tokio::task::spawn_blocking(move || prepare::prepare(&source, &input)).await??;
    ensure!(
        !cancel.is_cancelled() && Instant::now() < deadline,
        "native generation interrupted during preparation"
    );
    let logs = attempts::logs(&prepared.cluster);
    let result = run_room(job, fields, cancel, frozen, prepared, deadline).await;
    let mut observed = attempts::read(logs).await;
    drop(private_room);
    let mut result = result.map_err(|error| attempts::failure(error, &observed))?;
    for (name, shard) in &mut result.shards {
        shard.capture.attempts = observed.remove(name).flatten();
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
) -> Result<NativeGeneration> {
    let name = prepared.cluster.master().name.clone();
    let options = DriverOptions {
        profile: TelemetryProfile::Off,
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
    )?;
    let executables = std::mem::take(&mut prepared.executables);
    let capture = job.stage == NativeStage::AtGeneration;
    Arc::get_mut(&mut room)
        .context("unexpected shared generation room")?
        .set_generation_installations(executables, capture);
    prepared.ports.sockets.clear();
    let selected = prepared.selected.clone();
    let early = capture && job.playable.is_none();
    let sample = sample::take(&room, &prepared, &job, &fields, &selected, deadline);
    let outcome = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(anyhow!("native generation cancelled")),
        () = sleep_until(deadline) => Err(crate::model::Error::new(
            crate::model::ErrorCode::Timeout, format!("native generation timed out while waiting for {:?}", job.stage)
        ).into()),
        result = sample => result,
    };
    let samples = match outcome {
        Ok(samples) => samples,
        Err(error) => {
            let reported = room.driver_states();
            room.kill()
                .await
                .context("reap failed native generation room")?;
            return Err(error.context(format!(
                "sample {:?}; shard states: {:?}",
                job.stage,
                reported
                    .iter()
                    .map(|(name, state)| (name, &state.failure, &state.load_failure))
                    .collect::<Vec<_>>()
            )));
        }
    };
    let stop = if early {
        room.kill().await
    } else {
        room.shutdown_priority().await
    }
    .context("stop generation room")?;
    for shard in stop.shards {
        ensure!(
            matches!(shard.result, Outcome::Success { ref value }
                if (early || (value.returncode == Some(0) && !value.forced)) && value.output_drained && value.protocol_error.is_none()),
            "unclean shutdown of generated shard {}: {:?}",
            shard.shard,
            shard.result
        );
    }
    prepared.ports = Default::default();
    ensure!(!cancel.is_cancelled(), "native generation cancelled");
    let samples = samples.decode(&selected, &fields).await?;
    let mut shards = BTreeMap::new();
    let mut refs = Vec::with_capacity(samples.len());
    for (name, SavedMap { source, mut map }) in samples {
        refs.push(source);
        map.origin.stage = if capture {
            MapStage::AtGeneration
        } else {
            MapStage::AfterStartup
        };
        map.origin
            .build_version
            .get_or_insert_with(|| frozen.build.clone());
        let playable_snapshot = if job.playable.is_some() {
            let session = saves::read_indexed_session(room.reader(), &name)?
                .context("stopped shard has no session")?;
            let directory = Path::new(&name).join("save/session").join(&session);
            let snapshot = saves::latest_world(room.reader(), &directory)?;
            Some(SnapshotRef {
                shard: name.clone(),
                session,
                snapshot,
            })
        } else {
            None
        };
        shards.insert(
            name,
            NativeShard {
                map,
                capture: NativeCapture {
                    attempts: None,
                    playable_snapshot,
                },
            },
        );
    }
    let result = NativeGeneration { shards };
    tokio::task::spawn_blocking(move || -> Result<_> {
        ensure!(
            !cancel.is_cancelled(),
            "native generation cancelled before publication"
        );
        if let Some(destination) = &job.snapshots {
            maps::export_snapshots(&RoomReader::open(selected)?, &refs, destination)?;
        }
        if let Some(destination) = &job.playable {
            prepare::publish_room(&prepared, &frozen, destination)?;
        }
        Ok(result)
    })
    .await?
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .context("native generation timed out")
}

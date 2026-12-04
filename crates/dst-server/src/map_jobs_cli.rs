use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader},
    num::NonZeroUsize,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use serde::Serialize;
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};

use crate::{
    maps::{MapFields, MapView},
    worldgen::{self, NativeGeneration, NativeJob, NativeStage, VanillaGeneration, VanillaRoom},
    worldgen_batch::{self, GenerationBatch},
};

#[derive(Clone, Copy, Default, ValueEnum)]
enum Backend {
    #[default]
    Game,
    Rust,
}

#[derive(Args)]
struct EngineArgs {
    /// Room configuration shared by all generated worlds.
    source: PathBuf,
    #[arg(long, value_enum, default_value_t)]
    engine: Backend,
    /// Dedicated server installation, required for the game engine.
    #[arg(long)]
    install: Option<PathBuf>,
    #[arg(long, value_enum)]
    stage: Option<NativeStage>,
    /// Time limit per dedicated server job, in seconds.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: Option<u64>,
    /// Include all projected map data.
    #[arg(long)]
    full: bool,
    /// Write one .cbor file per shard to a new directory (per input index in batches).
    #[arg(long)]
    maps: Option<PathBuf>,
}

impl EngineArgs {
    fn save_maps<'a>(
        &self,
        index: Option<usize>,
        shards: impl Iterator<Item = (&'a String, &'a MapView)>,
    ) -> Result<()> {
        let Some(root) = &self.maps else {
            return Ok(());
        };
        let directory = index.map(|i| root.join(i.to_string()));
        crate::files::publish_new_tree(directory.as_deref().unwrap_or(root), |path| {
            for (name, map) in shards {
                crate::configuration::validate_configured_shard_name(name)?;
                std::fs::write(path.join(format!("{name}.cbor")), map.to_cbor()?)?;
            }
            Ok(())
        })
    }

    fn game(&self) -> Result<NativeJob> {
        let install = self
            .install
            .as_ref()
            .context("provide --install for the game engine")?;
        let mut job = NativeJob::new(&self.source, install);
        job.stage = self.stage.unwrap_or_default();
        if let Some(timeout) = self.timeout {
            job.timeout = Duration::from_secs(timeout);
        }
        Ok(job)
    }

    fn rust(&self) -> Result<VanillaRoom> {
        ensure!(
            self.install.is_none(),
            "--install selects an installation for the game engine"
        );
        ensure!(
            self.stage != Some(NativeStage::AfterStartup),
            "the Rust engine generates the initial world, use --stage at-generation"
        );
        ensure!(
            self.timeout.is_none(),
            "--timeout applies to dedicated server jobs"
        );
        worldgen::read_vanilla_room(&self.source)
    }
}

#[derive(Args)]
pub(super) struct Single {
    #[command(flatten)]
    options: EngineArgs,
    /// Requested seeds by shard name, as JSON, @file, or - for stdin.
    #[arg(long, default_value = "{}")]
    seeds: String,
    #[arg(long)]
    snapshots: Option<PathBuf>,
    #[arg(long)]
    playable: Option<PathBuf>,
}

impl Single {
    pub async fn run(self, fields: MapFields, compact: bool) -> Result<()> {
        let seeds = super::super::input(&self.seeds)?;
        match self.options.engine {
            Backend::Game => {
                let mut job = self.options.game()?;
                job.seeds = seeds;
                job.snapshots = self.snapshots;
                job.playable = self.playable;
                let batch = worldgen_batch::generate_many(NonZeroUsize::MIN, [job], fields);
                consume(batch, |_, value| {
                    emit_native(value?, &self.options, None, compact)
                })
                .await
            }
            Backend::Rust => {
                let source = self.options.rust()?;
                let batch = GenerationBatch::single(move |cancel| {
                    worldgen::generate_vanilla(
                        &source,
                        &seeds,
                        &fields,
                        worldgen::GenerationOutput {
                            snapshots: self.snapshots.as_deref(),
                            playable: self.playable.as_deref(),
                            cancel: Some(&cancel),
                        },
                    )
                });
                consume(batch, |_, room| {
                    emit_vanilla(room?, &self.options, None, compact)
                })
                .await
            }
        }
    }
}

#[derive(Args)]
pub(super) struct Batch {
    #[command(flatten)]
    options: EngineArgs,
    /// A local JSON Lines file, with one object of shard seeds on each line.
    seeds_file: PathBuf,
    #[arg(long, default_value = "1")]
    jobs: NonZeroUsize,
}

impl Batch {
    pub async fn run(self, fields: MapFields) -> Result<()> {
        ensure!(
            self.seeds_file.is_file(),
            "batch seeds must be a regular file"
        );
        let seeds = BufReader::new(File::open(self.seeds_file)?)
            .lines()
            .map(|line| {
                serde_json::from_str::<BTreeMap<String, u32>>(&line?).context("parse shard seeds")
            });
        match self.options.engine {
            Backend::Game => {
                let template = self.options.game()?;
                let inputs = seeds.map(move |seeds| {
                    Ok(NativeJob {
                        seeds: seeds?,
                        ..template.clone()
                    })
                });
                emit_batch(
                    worldgen_batch::try_generate_many(self.jobs, inputs, fields),
                    |index, room| emit_native(room, &self.options, Some(index), true),
                )
                .await
            }
            Backend::Rust => {
                let source = self.options.rust()?;
                let batch = worldgen_batch::try_vanilla_rooms(
                    self.jobs,
                    seeds,
                    move || Ok(source),
                    fields,
                )?;
                emit_batch(batch, |index, world| {
                    emit_vanilla(world, &self.options, Some(index), true)
                })
                .await
            }
        }
    }
}

async fn emit_batch<T>(
    batch: GenerationBatch<T>,
    mut emit: impl FnMut(usize, T) -> Result<()>,
) -> Result<()> {
    let mut failures = 0;
    consume(batch, |index, value| match value {
        Ok(room) => emit(index, room),
        Err(error) => {
            failures += 1;
            let mut record = json!({"error": format!("{error:#}")});
            if let Some(error) = error.downcast_ref::<crate::model::Error>() {
                record["details"] = error.details.clone();
            }
            write(Some(index), &record, true)
        }
    })
    .await?;
    ensure!(failures == 0, "{failures} generation inputs failed");
    Ok(())
}

fn write(index: Option<usize>, value: &impl Serialize, compact: bool) -> Result<()> {
    match index {
        Some(index) => super::super::emit(&(index, value), compact),
        None => super::super::emit(value, compact),
    }
}

fn emit_native(
    room: NativeGeneration,
    options: &EngineArgs,
    index: Option<usize>,
    compact: bool,
) -> Result<()> {
    options.save_maps(
        index,
        room.shards.iter().map(|(name, shard)| (name, &shard.map)),
    )?;
    if options.full {
        return write(index, &room, compact);
    }
    let mut shards = BTreeMap::new();
    for (name, shard) in room.shards {
        let mut record = serde_json::to_value(shard.capture)?;
        record["map"] = super::summary(&shard.map);
        shards.insert(name, record);
    }
    write(index, &json!({"shards": shards}), compact)
}

fn emit_vanilla(
    room: VanillaGeneration,
    options: &EngineArgs,
    index: Option<usize>,
    compact: bool,
) -> Result<()> {
    options.save_maps(index, room.iter().map(|(name, shard)| (name, &shard.map)))?;
    if options.full {
        return write(index, &BTreeMap::from([("shards", room)]), compact);
    }
    let summaries = room
        .into_iter()
        .map(|(name, world)| {
            (
                name,
                json!({"attempt": world.attempt, "map": super::summary(&world.map)}),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    write(index, &json!({"shards": summaries}), compact)
}

async fn consume<T>(
    mut batch: GenerationBatch<T>,
    mut output: impl FnMut(usize, Result<T>) -> Result<()>,
) -> Result<()> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let result = async {
        loop {
            let next = tokio::select! {
                biased;
                _ = interrupt.recv() => bail!("generation interrupted"),
                _ = terminate.recv() => bail!("generation terminated"),
                next = batch.next() => next,
            };
            let Some((index, result)) = next else {
                return Ok(());
            };
            output(index, result)?;
        }
    }
    .await;
    batch.close().await;
    result
}

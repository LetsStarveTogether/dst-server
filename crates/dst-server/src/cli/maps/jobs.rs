use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    num::NonZeroUsize,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use serde::Serialize;
use serde_json::{Value, json};

use super::{MapSummary, SortedKeys, shard_summaries, summary};
use crate::{
    cli::{Output, input, until_signal},
    maps::{MapFields, MapView},
    model::{self, Error, ErrorCode},
    worldgen::{
        self, NativeCapture, NativeGeneration, NativeJob, NativeStage, VanillaGeneration,
        VanillaRoom,
    },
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

#[derive(Serialize)]
#[serde(untagged)]
enum Record {
    Native(NativeGeneration),
    Vanilla {
        shards: VanillaGeneration,
    },
    Summary {
        shards: SortedKeys<BTreeMap<String, ShardSummary>>,
    },
    Failure {
        #[serde(skip_serializing_if = "Option::is_none")]
        details: Option<Value>,
        error: String,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum ShardSummary {
    Native {
        #[serde(flatten)]
        capture: NativeCapture,
        map: MapSummary,
    },
    Vanilla {
        attempt: u8,
        map: MapSummary,
    },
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
        let destination = directory.as_deref().unwrap_or(root);
        crate::files::publish_new_tree(destination, |path| {
            for (name, map) in shards {
                crate::configuration::validate_configured_shard_name(name)?;
                std::fs::write(path.join(format!("{name}.cbor")), map.to_cbor()?)?;
            }
            Ok(())
        })
        .with_context(|| format!("save maps to {}", destination.display()))
    }

    fn native_record(&self, index: Option<usize>, room: NativeGeneration) -> Result<Record> {
        self.save_maps(
            index,
            room.shards.iter().map(|(name, shard)| (name, &shard.map)),
        )?;
        if self.full {
            return Ok(Record::Native(room));
        }
        let shards = shard_summaries(room.shards, |shard| ShardSummary::Native {
            capture: shard.capture,
            map: summary(shard.map),
        });
        Ok(Record::Summary { shards })
    }

    fn vanilla_record(&self, index: Option<usize>, shards: VanillaGeneration) -> Result<Record> {
        self.save_maps(index, shards.iter().map(|(name, shard)| (name, &shard.map)))?;
        if self.full {
            return Ok(Record::Vanilla { shards });
        }
        let shards = shard_summaries(shards, |shard| ShardSummary::Vanilla {
            attempt: shard.attempt,
            map: summary(shard.map),
        });
        Ok(Record::Summary { shards })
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
    /// Publish a new playable room. Rust forest/cave pairs require a secondary named Caves.
    #[arg(long)]
    playable: Option<PathBuf>,
}

impl Single {
    pub async fn run(self, fields: MapFields, compact: bool) -> Result<()> {
        worldgen::check_destinations(
            self.snapshots.as_deref(),
            self.playable.as_deref(),
            self.options.maps.as_deref(),
        )?;
        let seeds = input(&self.seeds)?;
        match self.options.engine {
            Backend::Game => {
                let mut job = self.options.game()?;
                job.seeds = seeds;
                job.snapshots = self.snapshots;
                job.playable = self.playable;
                let batch = worldgen_batch::generate_many(NonZeroUsize::MIN, [job], fields);
                consume(batch, compact, |_, room| {
                    self.options.native_record(None, room?)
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
                consume(batch, compact, |_, room| {
                    self.options.vanilla_record(None, room?)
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

fn seed_rows(mut reader: impl BufRead) -> impl Iterator<Item = Result<BTreeMap<String, u32>>> {
    let mut line = Vec::new();
    let mut failed = false;
    std::iter::from_fn(move || {
        if failed {
            return None;
        }
        line.clear();
        // Leave space for CRLF and discard the rest of an oversized record before continuing.
        let read = reader
            .by_ref()
            .take(model::MAX_REQUEST_BYTES as u64 + 2)
            .read_until(b'\n', &mut line)
            .and_then(|n| {
                if n > model::MAX_REQUEST_BYTES && !line.ends_with(b"\n") {
                    reader.skip_until(b'\n')?;
                }
                Ok(n)
            });
        match read {
            Ok(0) => None,
            Ok(_) => {
                let row = line.strip_suffix(b"\n").unwrap_or(&line);
                let row = row.strip_suffix(b"\r").unwrap_or(row);
                Some(model::parse_json(row).context("parse shard seeds"))
            }
            Err(error) => {
                failed = true;
                Some(Err(error.into()))
            }
        }
    })
}

#[test]
fn invalid_seed_rows_do_not_shift_later_indices() {
    let mut input = br#"{"forest":1,"fore\u0073t":2}"#.to_vec();
    input.push(b'\n');
    input.extend(std::iter::repeat_n(b' ', model::MAX_REQUEST_BYTES + 2));
    input.extend_from_slice(b"{}\r\n{\"forest\":7}");
    let mut rows = seed_rows(input.as_slice());
    assert!(rows.next().unwrap().is_err());
    assert!(rows.next().unwrap().is_err());
    assert_eq!(rows.next().unwrap().unwrap()["forest"], 7);
    assert!(rows.next().is_none());
}

impl Batch {
    pub async fn run(self, fields: MapFields) -> Result<()> {
        ensure!(
            self.seeds_file.is_file(),
            "batch seeds must be a regular file"
        );
        let seeds = seed_rows(BufReader::new(File::open(self.seeds_file)?));
        match self.options.engine {
            Backend::Game => {
                let template = self.options.game()?;
                let inputs = seeds.map(move |seeds| {
                    Ok(NativeJob {
                        seeds: seeds?,
                        ..template.clone()
                    })
                });
                let batch = worldgen_batch::try_generate_many(self.jobs, inputs, fields);
                emit_batch(batch, |index, room| {
                    self.options.native_record(Some(index), room)
                })
                .await
            }
            Backend::Rust => {
                let source = self.options.rust()?;
                let batch =
                    worldgen_batch::try_vanilla_rooms(self.jobs, seeds, move || Ok(source), fields);
                emit_batch(batch, |index, room| {
                    self.options.vanilla_record(Some(index), room)
                })
                .await
            }
        }
    }
}

async fn emit_batch<T>(
    batch: GenerationBatch<T>,
    prepare: impl Fn(usize, T) -> Result<Record>,
) -> Result<()> {
    let mut failures = 0usize;
    consume(batch, true, |index, value| {
        let record = match value.and_then(|room| prepare(index, room)) {
            Ok(record) => record,
            Err(error) => {
                failures += 1;
                Record::Failure {
                    error: format!("{error:#}"),
                    details: error.downcast::<Error>().ok().map(|error| error.details()),
                }
            }
        };
        Ok((index, record))
    })
    .await?;
    if failures > 0 {
        bail!(
            Error::new(
                ErrorCode::PartialFailure,
                format!("{failures} generation inputs failed"),
            )
            .with_details(json!({"failed": failures}))
        );
    }
    Ok(())
}

pub(super) async fn consume<T, R: Serialize + Send + 'static>(
    mut batch: GenerationBatch<T>,
    compact: bool,
    mut prepare: impl FnMut(usize, Result<T>) -> Result<R>,
) -> Result<()> {
    let result = until_signal("generation", async {
        let mut out = Output::stdout()?;
        while let Some((index, result)) = batch.next_unacked().await {
            let record = prepare(index, result).inspect_err(|error| {
                // Single jobs report cleanup failures directly as the command error.
                if error
                    .downcast_ref::<Error>()
                    .is_some_and(Error::cleanup_failed)
                {
                    batch.acknowledge();
                }
            })?;
            out.send(record, compact).await?;
            batch.acknowledge();
        }
        Ok(())
    })
    .await;
    batch.close().await?;
    result
}

#[test]
fn native_summary_keeps_capture_fields_and_omits_cells() -> Result<()> {
    use clap::FromArgMatches;
    let matches = EngineArgs::augment_args(clap::Command::new("generate"))
        .try_get_matches_from(["generate", "."])?;
    let args = EngineArgs::from_arg_matches(&matches)?;
    let shard = worldgen::NativeShard {
        capture: NativeCapture {
            attempts: None,
            playable_snapshot: Some(crate::maps::SnapshotRef {
                shard: "Master".into(),
                session: "up".into(),
                snapshot: 2,
            }),
        },
        map: MapView {
            width: 2,
            height: 1,
            tiles: vec![2, 10],
            tile_names: BTreeMap::from([(2, "FOREST".into()), (10, "WATER".into())]),
            ..Default::default()
        },
    };
    let room = NativeGeneration {
        shards: BTreeMap::from([("Master".into(), shard)]),
    };
    assert_eq!(
        serde_json::to_string(&args.native_record(None, room)?)?,
        concat!(
            r#"{"shards":{"Master":{"attempts":null,"map":{"height":1,"origin":{"stage":"saved"},"#,
            r#""tile_names":{"10":"WATER","2":"FOREST"},"width":2},"#,
            r#""playable_snapshot":{"session":"up","shard":"Master","snapshot_id":2}}}}"#,
        )
    );
    Ok(())
}

#[tokio::test]
async fn cleanup_failure_survives_failed_json_output() {
    let batch = || {
        GenerationBatch::<()>::single(|_| {
            Err(Error::internal("shutdown failed")
                .with_cleanup_failure()
                .into())
        })
    };
    let error = consume(batch(), true, |_, _| {
        // JSON objects cannot have tuple keys.
        Ok(BTreeMap::from([((1, 2), 3)]))
    })
    .await
    .unwrap_err();
    let failure = error.downcast::<Error>().unwrap();
    assert!(failure.cleanup_failed());
    assert_eq!(failure.message, "generation input 0: shutdown failed");

    let direct = consume(batch(), true, |_, result| result)
        .await
        .unwrap_err();
    assert_eq!(direct.to_string(), "shutdown failed");
}

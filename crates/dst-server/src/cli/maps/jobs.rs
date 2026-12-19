use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    num::NonZeroUsize,
    path::PathBuf,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{MapSummary, SortedKeys, ViewOutput, shard_summaries, summary};
use crate::{
    cli::{Output, input, until_signal},
    maps::{
        self, Engine, GameEngine, GameStage, GenerateOptions, GeneratedShard, Generation, MapFields,
    },
    model::{self, Error, ErrorCode},
    saves::SnapshotRef,
    worldgen_batch::{GenerationBatch, try_generate_worlds, try_search_seeds},
};

#[derive(Clone, Copy, ValueEnum)]
enum Backend {
    Rust,
    Game,
}

#[derive(Args)]
struct EngineArgs {
    /// Configuration directory or JSON file. Omit for a new survival world.
    #[arg(long)]
    source: Option<PathBuf>,
    /// Use the built-in generator unless the dedicated server is explicitly selected.
    #[arg(long, value_enum)]
    engine: Option<Backend>,
    /// Dedicated server installation, required for the game engine.
    #[arg(long)]
    install: Option<PathBuf>,
    #[arg(long, value_enum)]
    stage: Option<GameStage>,
    /// Time limit per dedicated server job, in seconds.
    #[arg(long)]
    timeout: Option<f64>,
    /// Write one .cbor file per shard to a new directory (per input index in batches).
    #[arg(long)]
    maps: Option<PathBuf>,
}

impl EngineArgs {
    fn configure(self, options: &mut GenerateOptions, fields: MapFields) -> Result<()> {
        options.source = self.source.map(Into::into);
        options.fields = Some(fields);
        options.maps = self.maps;
        options.engine = match self.engine {
            Some(Backend::Game) => {
                let mut game = GameEngine::new(
                    self.install
                        .context("provide --install for the game engine")?,
                );
                if let Some(stage) = self.stage {
                    game.stage = stage;
                }
                if let Some(timeout) = self.timeout {
                    game.timeout = model::positive_duration("timeout", timeout)?;
                }
                Some(Engine::Game(game))
            }
            _ => {
                ensure!(self.install.is_none(), "--install requires --engine game");
                ensure!(
                    self.stage != Some(GameStage::AfterStartup),
                    "--stage after-startup requires --engine game"
                );
                ensure!(self.timeout.is_none(), "--timeout requires --engine game");
                self.engine.map(|_| Engine::Rust)
            }
        };
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Record {
    Full(Generation),
    Map(Box<GeneratedShard>),
    MapSummary(Box<SortedKeys<ShardSummary>>),
    Seed(u32),
    Summary {
        shards: SortedKeys<BTreeMap<String, ShardSummary>>,
    },
    Failure {
        #[serde(skip_serializing_if = "Option::is_none")]
        details: Option<Value>,
        error: String,
    },
}

impl Record {
    fn generated(room: Generation, full: bool) -> Self {
        if full {
            Self::Full(room)
        } else {
            Self::Summary {
                shards: shard_summaries(room.shards, ShardSummary::from),
            }
        }
    }
}

#[derive(Serialize)]
struct ShardSummary {
    requested_seed: Option<u32>,
    attempts: Option<maps::GenerationAttempts>,
    playable_snapshot: Option<SnapshotRef>,
    map: MapSummary,
}

impl From<GeneratedShard> for ShardSummary {
    fn from(shard: GeneratedShard) -> Self {
        Self {
            requested_seed: shard.requested_seed,
            attempts: shard.attempts,
            playable_snapshot: shard.playable_snapshot,
            map: summary(shard.map.into()),
        }
    }
}

#[derive(Args)]
struct Destinations {
    /// Copy the initial snapshots and metadata to a new directory.
    #[arg(long)]
    snapshots: Option<PathBuf>,
    /// Publish a new playable room.
    #[arg(long)]
    playable: Option<PathBuf>,
}

#[derive(Args)]
pub(super) struct Single {
    #[command(flatten)]
    engine: EngineArgs,
    /// Requested seeds by shard name, as JSON, @file, or - for stdin.
    #[arg(long)]
    seeds: Option<String>,
    #[command(flatten)]
    output: Destinations,
    /// Include all projected map data.
    #[arg(long)]
    full: bool,
}

impl Single {
    pub async fn run(self, fields: MapFields, compact: bool) -> Result<()> {
        let mut options = GenerateOptions::default();
        self.engine.configure(&mut options, fields)?;
        options.seeds = self.seeds.as_deref().map(input).transpose()?;
        options.snapshots = self.output.snapshots;
        options.playable = self.output.playable;
        let batch = try_generate_worlds(NonZeroUsize::MIN, [Ok(options)]);
        consume(batch, compact, |_, room| {
            Ok(Some(Record::generated(room?, self.full)))
        })
        .await
    }
}

#[derive(Args)]
pub(super) struct OneMap {
    seed: Option<u32>,
    #[command(flatten)]
    engine: EngineArgs,
    #[command(flatten)]
    output: Destinations,
    #[arg(long)]
    session: Option<String>,
    #[command(flatten)]
    view: ViewOutput,
}

impl OneMap {
    pub async fn run(
        self,
        mut fields: MapFields,
        compact: bool,
        make: fn(Option<u32>) -> GenerateOptions,
    ) -> Result<()> {
        let file = self.view.prepare(&mut fields)?;
        let mut options = make(self.seed);
        self.engine.configure(&mut options, fields)?;
        options.session = self.session;
        options.snapshots = self.output.snapshots;
        options.playable = self.output.playable;
        let batch = try_generate_worlds(NonZeroUsize::MIN, [Ok(options)]);
        consume(batch, compact, |_, value| {
            let shard = value?
                .shards
                .into_values()
                .next()
                .context("missing generated shard")?;
            if let Some(file) = &file {
                file.write(&shard.map)?;
            }
            Ok(Some(if self.view.full {
                Record::Map(Box::new(shard))
            } else {
                Record::MapSummary(Box::new(SortedKeys(shard.into())))
            }))
        })
        .await
    }
}

#[derive(Args)]
pub(super) struct Batch {
    #[command(flatten)]
    engine: EngineArgs,
    /// A local JSON Lines file, with one object of shard seeds on each line.
    seeds_file: PathBuf,
    #[arg(long, default_value_t = maps::DEFAULT_GENERATION_CONCURRENCY)]
    concurrency: NonZeroUsize,
    /// Include all projected map data.
    #[arg(long)]
    full: bool,
}

#[derive(Args)]
pub(super) struct Search {
    /// A regular JSON Lines file with one integer seed per line.
    seeds_file: PathBuf,
    #[arg(long, value_parser = super::super::parse_enum::<maps::seeds::TaskSet>)]
    task_set: Option<maps::seeds::TaskSet>,
    #[arg(long, value_parser = super::super::parse_enum::<maps::seeds::StartingVariety>)]
    starting_variety: Option<maps::seeds::StartingVariety>,
    #[arg(long, value_parser = maps::seeds::PrefabSwaps::GRASS)]
    grass: Option<String>,
    #[arg(long, value_parser = maps::seeds::PrefabSwaps::TWIGS)]
    twigs: Option<String>,
    #[arg(long, value_parser = maps::seeds::PrefabSwaps::BERRIES)]
    berries: Option<String>,
    #[arg(long = "require-task")]
    required_tasks: Vec<String>,
    #[arg(long = "require-layout")]
    required_layouts: Vec<String>,
    /// Maximum seeds in flight. Defaults to the available CPU parallelism.
    #[arg(long, default_value_t = maps::default_search_concurrency())]
    concurrency: NonZeroUsize,
}

impl Search {
    pub async fn run(self) -> Result<()> {
        ensure!(
            self.seeds_file.is_file(),
            "search seeds must be a regular file"
        );
        let rows = seed_rows(BufReader::new(File::open(self.seeds_file)?));
        let options = maps::seeds::SearchOptions {
            task_set: self.task_set.unwrap_or_default(),
            starting_variety: self.starting_variety.unwrap_or_default(),
            seed_filter: maps::SeedFilter {
                tasks: self.required_tasks,
                assigned_layouts: self.required_layouts,
                grass: self.grass,
                twigs: self.twigs,
                berries: self.berries,
                ..Default::default()
            },
            concurrency: self.concurrency,
        };
        let batch = try_search_seeds(rows, options);
        emit_batch(batch, |seed| seed.map(Record::Seed)).await
    }
}

fn seed_rows<T: DeserializeOwned>(mut reader: impl BufRead) -> impl Iterator<Item = Result<T>> {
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
                Some(model::parse_json(row).context("parse seed row"))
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
    let mut rows = seed_rows::<BTreeMap<String, u32>>(input.as_slice());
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
        let mut template = GenerateOptions::default();
        self.engine.configure(&mut template, fields)?;
        let rows = seed_rows(BufReader::new(File::open(self.seeds_file)?));
        let inputs = rows.enumerate().map(move |(index, row)| {
            let seeds = row?;
            let mut options = template.clone();
            options.seeds = Some(seeds);
            if let Some(path) = &mut options.maps {
                path.push(index.to_string());
            }
            Ok(options)
        });
        let batch = try_generate_worlds(self.concurrency, inputs);
        emit_batch(batch, |room| Some(Record::generated(room, self.full))).await
    }
}

async fn emit_batch<T>(
    batch: GenerationBatch<T>,
    project: impl Fn(T) -> Option<Record>,
) -> Result<()> {
    let mut failures = 0usize;
    consume(batch, true, |index, value| {
        let record = match value {
            Ok(value) => project(value),
            Err(error) => {
                failures += 1;
                Some(Record::Failure {
                    error: format!("{error:#}"),
                    details: error.downcast::<Error>().ok().map(|error| error.details()),
                })
            }
        };
        Ok(record.map(|value| (index, value)))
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
    mut prepare: impl FnMut(usize, Result<T>) -> Result<Option<R>>,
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
            if let Some(record) = record {
                out.send(record, compact).await?;
            }
            batch.acknowledge();
        }
        Ok(())
    })
    .await;
    batch.close().await?;
    result
}

#[test]
fn summary_keeps_generation_fields_and_omits_cells() -> Result<()> {
    let shard = GeneratedShard {
        placements: None,
        swaps: None,
        requested_seed: Some(0),
        attempts: None,
        playable_snapshot: Some(SnapshotRef {
            shard: "Master".into(),
            session: "up".into(),
            snapshot_id: 2,
        }),
        map: dst_worldgen::MapView {
            width: 2,
            height: 1,
            tiles: vec![2, 10],
            tile_names: BTreeMap::from([(2, "FOREST".into()), (10, "WATER".into())]),
            ..Default::default()
        }
        .into(),
    };
    let full = serde_json::to_value(Record::Map(Box::new(shard.clone())))?;
    assert_eq!(full["requested_seed"], 0);
    assert_eq!(full["map"]["tiles"], json!([2, 10]));
    let room = Generation {
        shards: BTreeMap::from([("Master".into(), shard)]),
    };
    let report = serde_json::to_value(Record::generated(room, false))?;
    let shard = &report["shards"]["Master"];
    assert_eq!(shard["requested_seed"], 0);
    assert_eq!(shard["playable_snapshot"]["snapshot_id"], 2);
    assert_eq!(shard["map"]["tile_names"]["10"], "WATER");
    assert!(shard["map"].get("tiles").is_none());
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
        Ok(Some(BTreeMap::from([((1, 2), 3)])))
    })
    .await
    .unwrap_err();
    let failure = error.downcast::<Error>().unwrap();
    assert!(failure.cleanup_failed());
    assert_eq!(failure.message, "generation input 0: shutdown failed");

    let direct = consume(batch(), true, |_, result| result.map(Some))
        .await
        .unwrap_err();
    assert_eq!(direct.to_string(), "shutdown failed");
}

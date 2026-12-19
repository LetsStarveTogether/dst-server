//! Generate a new world from the selected configuration without modifying its source.
use std::{collections::BTreeMap, num::NonZeroUsize, path::PathBuf, sync::Arc, time::Duration};

use serde::Serialize;

use super::{MapFields, MapView, seeds::PrefabSwaps};
pub use crate::worldgen::{NativeAttempts as GenerationAttempts, NativeStage as GameStage};
use crate::{
    Error, Result,
    config::ClusterConfig,
    saves::{Save, SnapshotRef},
    worldgen_batch,
};

pub const DEFAULT_GENERATION_CONCURRENCY: NonZeroUsize = NonZeroUsize::MIN;

#[derive(Clone, Debug)]
pub enum GenerateSource {
    Config(Arc<ClusterConfig>),
    Path(PathBuf),
    Save(Save),
}

impl From<ClusterConfig> for GenerateSource {
    fn from(value: ClusterConfig) -> Self {
        Self::Config(Arc::new(value))
    }
}

impl From<&ClusterConfig> for GenerateSource {
    fn from(value: &ClusterConfig) -> Self {
        value.clone().into()
    }
}

impl From<Save> for GenerateSource {
    fn from(value: Save) -> Self {
        Self::Save(value)
    }
}

impl From<&Save> for GenerateSource {
    fn from(value: &Save) -> Self {
        value.clone().into()
    }
}

impl<P: Into<PathBuf>> From<P> for GenerateSource {
    fn from(value: P) -> Self {
        Self::Path(value.into())
    }
}

#[derive(Clone, Debug, Default)]
pub enum Engine {
    #[default]
    Rust,
    Game(GameEngine),
}

/// Opt into local game execution only for trusted scripts and Mods.
#[derive(Clone, Debug)]
pub struct GameEngine {
    pub install: PathBuf,
    pub stage: GameStage,
    pub timeout: Duration,
}

impl GameEngine {
    pub fn new(install: impl Into<PathBuf>) -> Self {
        Self {
            install: install.into(),
            stage: GameStage::default(),
            timeout: Duration::from_secs(900),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Location {
    #[default]
    Surface,
    Cave,
}

#[derive(Clone, Debug, Default)]
pub struct GenerateOptions {
    pub source: Option<GenerateSource>,
    pub engine: Option<Engine>,
    pub fields: Option<MapFields>,
    /// A single map uses `location` and `seed`. A whole world uses `seeds` by shard directory.
    pub location: Option<Location>,
    pub seed: Option<u32>,
    pub seeds: Option<BTreeMap<String, u32>>,
    /// Explicit session identifier for one Rust-generated shard.
    pub session: Option<String>,
    /// Publish the original snapshots and metadata to a new directory.
    pub snapshots: Option<PathBuf>,
    /// Publish a stopped, playable cluster to a new directory.
    pub playable: Option<PathBuf>,
    /// Publish one encoded map per shard to a new directory.
    pub maps: Option<PathBuf>,
}

impl GenerateOptions {
    pub fn from_source(source: impl Into<GenerateSource>) -> Self {
        Self {
            source: Some(source.into()),
            ..Default::default()
        }
    }

    pub fn surface(seed: Option<u32>) -> Self {
        Self {
            location: Some(Location::Surface),
            seed,
            ..Default::default()
        }
    }

    pub fn cave(seed: Option<u32>) -> Self {
        Self {
            location: Some(Location::Cave),
            seed,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Generation {
    pub shards: BTreeMap<String, GeneratedShard>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Placement {
    pub name: String,
    pub room: String,
    /// Lower left tile of the square reserved for this ground layout.
    pub tile: [i32; 2],
    /// World position at zero layout offset.
    pub position: super::Point,
}

#[derive(Clone, Debug, Serialize)]
pub struct GeneratedShard {
    pub map: MapView,
    pub requested_seed: Option<u32>,
    pub attempts: Option<GenerationAttempts>,
    pub playable_snapshot: Option<SnapshotRef>,
    /// Ground layouts that fit on the successful attempt, in placement order.
    /// The game engine does not report these.
    pub placements: Option<Vec<Placement>>,
    /// Starting resource varieties selected by the Rust generator.
    pub swaps: Option<PrefabSwaps>,
}

#[derive(Clone, Debug, Default)]
pub struct Generator {
    defaults: GenerateOptions,
}

impl Generator {
    pub fn new(defaults: GenerateOptions) -> Self {
        Self { defaults }
    }

    /// Apply instance defaults only to omitted options, including an omitted seed collection.
    pub fn options(&self, options: GenerateOptions) -> GenerateOptions {
        let mut defaults = self.defaults.clone();
        if options.seeds.is_some() {
            defaults.location = None;
            defaults.seed = None;
        }
        if options.location.is_some() {
            defaults.seeds = None;
        }
        GenerateOptions {
            source: options.source.or(defaults.source),
            engine: options.engine.or(defaults.engine),
            fields: options.fields.or(defaults.fields),
            location: options.location.or(defaults.location),
            seed: options.seed.or(defaults.seed),
            seeds: options.seeds.or(defaults.seeds),
            session: options.session.or(defaults.session),
            snapshots: options.snapshots.or(defaults.snapshots),
            playable: options.playable.or(defaults.playable),
            maps: options.maps.or(defaults.maps),
        }
    }

    pub async fn generate(&self) -> Result<Generation> {
        self.generate_with(GenerateOptions::default()).await
    }

    pub async fn generate_with(&self, options: GenerateOptions) -> Result<Generation> {
        generate_with(self.options(options)).await
    }

    pub fn generate_many(
        &self,
        inputs: impl IntoIterator<Item = GenerateOptions, IntoIter: Send + 'static>,
    ) -> GenerationBatch {
        self.generate_many_with(inputs, DEFAULT_GENERATION_CONCURRENCY)
    }

    pub fn generate_many_with(
        &self,
        inputs: impl IntoIterator<Item = GenerateOptions, IntoIter: Send + 'static>,
        concurrency: NonZeroUsize,
    ) -> GenerationBatch {
        let generator = self.clone();
        generate_many_with(
            inputs
                .into_iter()
                .map(move |options| generator.options(options)),
            concurrency,
        )
    }
}

pub async fn generate() -> Result<Generation> {
    generate_with(GenerateOptions::default()).await
}

pub async fn generate_with(options: GenerateOptions) -> Result<Generation> {
    let mut batch = generate_many([options]);
    batch
        .next()
        .await
        .ok_or_else(|| Error::internal("missing generation result"))?
        .1
}

pub async fn generate_surface(seed: u32) -> Result<GeneratedShard> {
    generate_shard(GenerateOptions::surface(Some(seed))).await
}

pub async fn generate_cave(seed: u32) -> Result<GeneratedShard> {
    generate_shard(GenerateOptions::cave(Some(seed))).await
}

/// Generate one surface or cave. Use [generate_with] for a whole world.
pub async fn generate_shard(options: GenerateOptions) -> Result<GeneratedShard> {
    if options.location.is_none() {
        return Err(Error::invalid(
            "location",
            "select a surface or cave to generate one shard",
        ));
    }
    generate_with(options)
        .await?
        .shards
        .into_values()
        .next()
        .ok_or_else(|| Error::internal("missing generated shard"))
}

/// Bounded delivery in completion order, with the original zero-based input index.
pub struct GenerationBatch(worldgen_batch::GenerationBatch<Generation>);

impl GenerationBatch {
    pub async fn next(&mut self) -> Option<(usize, Result<Generation>)> {
        self.0
            .next()
            .await
            .map(|(index, result)| (index, result.map_err(Error::from)))
    }

    /// Stop admitting inputs and wait for all running workers to finish cleanup.
    pub async fn close(&mut self) -> Result<()> {
        self.0.close().await
    }
}

pub fn generate_many(
    inputs: impl IntoIterator<Item = GenerateOptions, IntoIter: Send + 'static>,
) -> GenerationBatch {
    generate_many_with(inputs, DEFAULT_GENERATION_CONCURRENCY)
}

pub fn generate_many_with(
    inputs: impl IntoIterator<Item = GenerateOptions, IntoIter: Send + 'static>,
    concurrency: NonZeroUsize,
) -> GenerationBatch {
    GenerationBatch(worldgen_batch::try_generate_worlds(
        concurrency,
        inputs.into_iter().map(Ok),
    ))
}

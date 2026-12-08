//! Host-side map operations. All CLI inputs use the same SDK paths as Python.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::{
    Serialize, Serializer,
    de::{DeserializeOwned, IntoDeserializer},
};

use crate::{
    files::RoomReader,
    maps::{self, ImageFormat, MapFields, RenderOptions},
};
use dst_worldgen::vanilla::{
    StartingVariety, TaskSet, TerrainStage, choose_layouts, choose_tasks, surface_map,
};

mod jobs;

#[derive(Args)]
pub(super) struct Arguments {
    /// Optional layers as JSON, @file, or - for stdin.
    #[arg(long, global = true, default_value = "{}")]
    fields: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Source {
    /// World, CBOR or embedded SVG file, or a room/cluster archive with --shard.
    source: PathBuf,
    #[arg(long)]
    shard: Option<String>,
    /// Select this exact snapshot in the shard's current session.
    #[arg(long, requires = "shard")]
    snapshot: Option<u64>,
}

impl Source {
    async fn read(self, fields: MapFields) -> Result<maps::MapView> {
        maps::read_path(self.source, self.shard, self.snapshot, fields).await
    }
}

#[derive(Subcommand)]
enum Command {
    /// Inspect a map or write its selected fields to a .cbor file.
    Read {
        #[command(flatten)]
        source: Source,
        #[command(flatten)]
        view: ViewOutput,
    },
    /// Export the map or its preview. The file extension selects the format.
    Render {
        #[command(flatten)]
        source: Source,
        #[arg(long)]
        output: PathBuf,
        #[command(flatten)]
        drawing: Drawing,
    },
    /// Read the source description from a PNG, JPEG or SVG.
    ImageOrigin { image: PathBuf },
    /// Compare two world files, rooms or cluster archives.
    Compare {
        left: PathBuf,
        right: PathBuf,
        #[arg(long)]
        left_shard: Option<String>,
        #[arg(long)]
        right_shard: Option<String>,
        #[arg(long, requires = "left_shard")]
        left_snapshot: Option<u64>,
        #[arg(long, requires = "right_shard")]
        right_snapshot: Option<u64>,
        /// Compare terrain at explicit origins and a size, as JSON or @file.
        #[arg(long)]
        region: Option<String>,
    },
    /// Compare all vanilla world data in two generation-stage world files.
    CompareGenerated { left: PathBuf, right: PathBuf },
    /// Ask a running room for one coordinated save, then read all its shards.
    Refresh {
        room: PathBuf,
        #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
        /// Copy the exact files and their metadata to a new directory.
        #[arg(long)]
        snapshots: Option<PathBuf>,
    },
    /// Copy exact saved world files and their same-number metadata into a new directory.
    Export {
        room: PathBuf,
        destination: PathBuf,
        /// Array of {shard, session, snapshot_id} records, as JSON or @file.
        selected: String,
    },
    /// Generate a room with the dedicated server or the built-in Rust generator.
    Generate(jobs::Single),
    /// Generate rooms from a JSON Lines seed file and emit indexed results as JSON Lines.
    GenerateMany(jobs::Batch),
    /// Build the mainland and lunar region story graphs for a small vanilla surface without roads.
    SurfaceStory { seed: u32 },
    /// Compute the small cave's first room graph and layout assignments.
    CaveStory { seed: u32 },
    /// Return road control points in tile coordinates on the first small surface attempt.
    SurfaceRoads { seed: u32 },
    /// Compute both lunar bridges and the final site positions on a small vanilla surface without roads.
    SurfaceSites { seed: u32 },
    /// Generate and render a complete vanilla surface, including retries.
    SurfaceWorld {
        seed: u32,
        /// Optional room configuration for supported gameplay settings.
        #[arg(long)]
        source: Option<PathBuf>,
        #[command(flatten)]
        view: ViewOutput,
    },
    /// Preview a small roadless surface. Defaults to the land connection stage.
    SurfaceTerrain(Terrain),
    /// Preview a small cave from terrain conversion through maze and room population.
    CaveTerrain(Terrain),
    /// Run vanilla prefab swaps and task selection from a seed.
    ChooseTasks(VanillaOptions),
    /// Allocate layouts to vanilla tasks with the default layout density.
    ChooseLayouts(VanillaOptions),
}

#[derive(Args)]
struct Terrain {
    seed: u32,
    /// The world generation stage at which to take the map.
    #[arg(long, value_parser = parse_option::<TerrainStage>)]
    stage: Option<TerrainStage>,
    #[command(flatten)]
    view: ViewOutput,
}

#[derive(Args)]
struct ViewOutput {
    /// Write a CBOR map or an SVG, PNG or JPEG preview.
    #[arg(long)]
    output: Option<PathBuf>,
    #[command(flatten)]
    drawing: Drawing,
    /// Include every terrain cell in the JSON output.
    #[arg(long)]
    full: bool,
}

#[derive(Args)]
struct Drawing {
    /// Render options for the output image, as JSON or @file.
    #[arg(long, requires = "output")]
    overlays: Option<String>,
    /// Embed the source map as CBOR in the SVG output.
    #[arg(long, requires = "output")]
    embed_map: bool,
}

impl Terrain {
    async fn show(
        self,
        fields: MapFields,
        compact: bool,
        project: fn(u32, TerrainStage, &MapFields) -> Result<maps::MapView>,
    ) -> Result<()> {
        self.view
            .show(fields, compact, move |fields| {
                project(
                    self.seed,
                    self.stage.unwrap_or(TerrainStage::Connected),
                    fields,
                )
            })
            .await
    }
}

impl ViewOutput {
    async fn show(
        self,
        mut fields: MapFields,
        compact: bool,
        project: impl FnOnce(&MapFields) -> Result<maps::MapView> + Send + 'static,
    ) -> Result<()> {
        let options = self.drawing.options(&mut fields)?;
        tokio::task::spawn_blocking(move || self.write(project(&fields)?, &options, compact))
            .await?
    }

    fn write(&self, map: maps::MapView, options: &RenderOptions, compact: bool) -> Result<()> {
        if let Some(path) = &self.output {
            write_map(path, &map, options)?;
        }
        if self.full {
            super::emit(&map, compact)
        } else {
            super::emit(&SortedKeys(summary(map)), compact)
        }
    }
}

#[derive(Args)]
struct VanillaOptions {
    seed: u32,
    #[arg(long, default_value = "default")]
    task_set: String,
    #[arg(long, default_value = "default")]
    starting_variety: String,
}

impl VanillaOptions {
    fn selection<T: Serialize>(
        self,
        compact: bool,
        select: fn(u32, TaskSet, StartingVariety) -> Result<T>,
    ) -> Result<()> {
        let task = parse_option(&self.task_set)?;
        let variety = parse_option(&self.starting_variety)?;
        super::emit(&select(self.seed, task, variety)?, compact)
    }
}

fn parse_option<T: DeserializeOwned>(value: &str) -> Result<T, serde::de::value::Error> {
    T::deserialize(value.into_deserializer())
}

#[derive(Serialize)]
struct MapSummary {
    origin: maps::MapOrigin,
    width: u32,
    height: u32,
    tile_names: BTreeMap<u16, String>,
}

fn summary(map: maps::MapView) -> MapSummary {
    MapSummary {
        origin: map.origin,
        width: map.width,
        height: map.height,
        tile_names: map.tile_names,
    }
}

fn shard_summaries<T, U>(
    shards: BTreeMap<String, T>,
    project: impl Fn(T) -> U,
) -> SortedKeys<BTreeMap<String, U>> {
    SortedKeys(
        shards
            .into_iter()
            .map(|(name, shard)| (name, project(shard)))
            .collect(),
    )
}

// Summaries and export receipts use lexicographic JSON keys, including numeric tile IDs.
struct SortedKeys<T>(T);

impl<T: Serialize> Serialize for SortedKeys<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde_json::to_value(&self.0)
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

#[derive(Serialize)]
struct RenderReceipt {
    output: PathBuf,
}

#[derive(Serialize)]
struct ExportReceipt {
    path: PathBuf,
    snapshots: Vec<maps::SnapshotRef>,
}

fn write_map(output: &Path, map: &maps::MapView, options: &RenderOptions) -> Result<()> {
    let extension = output
        .extension()
        .and_then(|s| s.to_str())
        .context("output must end in .cbor, .svg, .png, .jpg or .jpeg")?;
    let bytes = if extension.eq_ignore_ascii_case("cbor") {
        ensure!(
            !options.embed_map
                && options.patch.is_none()
                && !options.roads
                && options.prefabs.is_empty(),
            "select CBOR map data with --fields. Drawing options require image output"
        );
        map.to_cbor()?
    } else {
        map.render(extension.parse::<ImageFormat>()?, options)?
    };
    std::fs::write(output, bytes).with_context(|| format!("write map {}", output.display()))
}

impl Drawing {
    fn options(&self, fields: &mut MapFields) -> Result<RenderOptions> {
        // A full-map tile preview can exceed the room RPC envelope's size.
        let mut options: RenderOptions =
            super::read_input(self.overlays.as_deref().unwrap_or("{}"), |reader| {
                use std::io::Read;
                Ok(serde_json::from_reader(
                    reader.take(dst_worldgen::MAX_SAVE_BYTES as u64),
                )?)
            })?;
        options.embed_map |= self.embed_map;
        fields.roads |= options.roads;
        fields.prefabs.extend(options.prefabs.iter().cloned());
        Ok(options)
    }
}

pub(super) async fn run(args: Arguments, compact: bool) -> Result<()> {
    let mut fields: MapFields = super::input(&args.fields)?;
    match args.command {
        Command::Read { source, view } => {
            let options = view.drawing.options(&mut fields)?;
            let map = source.read(fields).await?;
            tokio::task::spawn_blocking(move || view.write(map, &options, compact)).await?
        }
        Command::Render {
            source,
            output,
            drawing,
        } => {
            super::json_path(&output)?;
            let overlays = drawing.options(&mut fields)?;
            let map = source.read(fields).await?;
            let receipt = tokio::task::spawn_blocking(move || {
                write_map(&output, &map, &overlays).map(|()| RenderReceipt { output })
            })
            .await??;
            super::emit(&receipt, compact)
        }
        Command::ImageOrigin { image } => {
            let origin =
                tokio::task::spawn_blocking(move || maps::read_image_origin(&image)).await??;
            super::emit(&origin, compact)
        }
        Command::Compare {
            left,
            right,
            left_shard,
            right_shard,
            left_snapshot,
            right_snapshot,
            region,
        } => {
            let projection = if region.is_some() {
                MapFields::default()
            } else {
                fields.clone()
            };
            let (left, right) = tokio::try_join!(
                maps::read_path(left, left_shard, left_snapshot, projection.clone()),
                maps::read_path(right, right_shard, right_snapshot, projection),
            )?;
            if let Some(region) = region {
                super::emit(
                    &left.compare_terrain_region(&right, &super::input(&region)?)?,
                    compact,
                )
            } else {
                super::emit(&left.compare(&right, &fields)?, compact)
            }
        }
        Command::CompareGenerated { left, right } => super::emit(
            &maps::compare_generated(
                &maps::read_world_bytes(&left)?,
                &maps::read_world_bytes(&right)?,
            )?,
            compact,
        ),
        Command::Refresh {
            room,
            timeout,
            snapshots,
        } => {
            super::until_signal("map refresh", async {
                let maps = maps::refresh_room(
                    room,
                    fields,
                    Duration::from_secs(timeout),
                    snapshots.as_deref(),
                )
                .await?;
                super::send_json(shard_summaries(maps, summary), compact).await
            })
            .await
        }
        Command::Export {
            room,
            destination,
            selected,
        } => {
            super::json_path(&destination)?;
            let selected: Vec<maps::SnapshotRef> = super::input(&selected)?;
            let export = crate::worldgen_batch::GenerationBatch::single(move |cancel| {
                maps::export_snapshots(&RoomReader::open(room)?, &selected, &destination, &cancel)?;
                Ok(ExportReceipt {
                    path: destination,
                    snapshots: selected,
                })
            });
            jobs::consume(export, compact, |_, receipt| receipt.map(SortedKeys)).await
        }
        Command::Generate(job) => job.run(fields, compact).await,
        Command::GenerateMany(jobs) => jobs.run(fields).await,
        Command::SurfaceStory { seed } => {
            super::emit(&dst_worldgen::vanilla::story::surface_story(seed)?, compact)
        }
        Command::CaveStory { seed } => {
            super::emit(&dst_worldgen::vanilla::story::cave_story(seed)?, compact)
        }
        Command::SurfaceRoads { seed } => {
            super::emit(&dst_worldgen::vanilla::story::surface_roads(seed)?, compact)
        }
        Command::SurfaceSites { seed } => {
            super::emit(&crate::worldgen::surface_sites(seed, || Ok(()))?, compact)
        }
        Command::SurfaceWorld { seed, source, view } => {
            view.show(fields, compact, move |fields| {
                let source = source
                    .as_deref()
                    .map(crate::worldgen::read_vanilla_room)
                    .transpose()?;
                Ok(crate::worldgen::generate_surface(
                    seed,
                    source.as_ref(),
                    fields,
                    None,
                    Default::default(),
                )?
                .map)
            })
            .await
        }
        Command::SurfaceTerrain(options) => options.show(fields, compact, surface_map).await,
        Command::CaveTerrain(options) => {
            options
                .show(fields, compact, dst_worldgen::vanilla::cave_map)
                .await
        }
        Command::ChooseTasks(options) => options.selection(compact, choose_tasks),
        Command::ChooseLayouts(options) => options.selection(compact, choose_layouts),
    }
}

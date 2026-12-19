//! Host-side map operations. All CLI inputs use the same SDK paths as Python.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::{Serialize, Serializer};

use crate::{
    files::RoomReader,
    maps::{self, ImageFormat, MapFields, MapLayer, RenderOptions, seeds},
};
use dst_worldgen::{GeneratedWorld, MapView, WorldKey, WorldValue};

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
    async fn read(self, fields: MapFields) -> Result<MapView> {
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
    /// Render a PNG, lossless WebP or SVG preview. Use map read to export CBOR.
    Render {
        #[command(flatten)]
        source: Source,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        overwrite: bool,
        #[command(flatten)]
        drawing: Drawing,
    },
    /// Read the source description from a PNG, WebP or SVG.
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
    CompareGenerated {
        left: PathBuf,
        right: PathBuf,
        /// Include generation metadata, the saved starting season and world overrides.
        #[arg(long)]
        details: bool,
    },
    /// Ask a running room for one coordinated save, then read all its shards.
    Refresh {
        room: PathBuf,
        #[arg(long, default_value_t = crate::model::COMMAND_TIMEOUT)]
        timeout: f64,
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
    /// Generate a complete surface, including retries.
    GenerateSurface(jobs::OneMap),
    /// Generate a complete cave, including retries.
    GenerateCave(jobs::OneMap),
    /// Analyze tasks, layouts and first-attempt terrain.
    #[command(subcommand)]
    Seeds(SeedCommand),
}

#[derive(Subcommand)]
enum SeedCommand {
    /// Build the mainland and lunar region story graphs.
    SurfaceStory { seed: u32 },
    /// Compute the cave's first room graph and layout assignments.
    CaveStory { seed: u32 },
    /// Return road control points in tile coordinates on the first surface attempt.
    SurfaceRoads { seed: u32 },
    /// Compute both lunar bridges and the final site positions.
    SurfaceSites { seed: u32 },
    /// Project terrain from the first attempt without retrying.
    Preview(Terrain),
    /// Emit seeds satisfying all required tasks and layouts, one match per line.
    Search(jobs::Search),
    /// Run vanilla prefab swaps and task selection from a seed.
    ChooseTasks(VanillaOptions),
    /// Allocate layouts to vanilla tasks with the default layout density.
    ChooseLayouts(VanillaOptions),
}

#[derive(Args)]
struct Terrain {
    seed: u32,
    /// Preview the surface or a cave.
    #[arg(long, value_parser = super::parse_enum::<maps::Location>, default_value = "surface")]
    location: maps::Location,
    /// The world generation stage at which to take the map.
    #[arg(long, value_parser = super::parse_enum::<seeds::TerrainStage>)]
    stage: Option<seeds::TerrainStage>,
    #[command(flatten)]
    view: ViewOutput,
}

#[derive(Args)]
struct ViewOutput {
    /// Write the map as CBOR or preview it as PNG, lossless WebP or SVG.
    #[arg(long)]
    output: Option<PathBuf>,
    #[arg(long, requires = "output")]
    overwrite: bool,
    #[command(flatten)]
    drawing: Drawing,
    /// Include every terrain cell in the JSON output.
    #[arg(long)]
    full: bool,
}

#[derive(Args, Default, PartialEq)]
struct Drawing {
    /// PNG or WebP pixels per world unit (minimum and default 1).
    #[arg(long, requires = "output")]
    scale: Option<u32>,
    /// Comma-separated layers, e.g. default,bosses or terrain for terrain alone.
    #[arg(long, requires = "output", value_delimiter = ',')]
    layers: Option<Vec<MapLayer>>,
    /// Comma-separated layers to hide, e.g. roads,wormholes.
    #[arg(long, requires = "output", value_delimiter = ',')]
    exclude: Vec<MapLayer>,
    /// Comma-separated prefab names to mark.
    #[arg(long, requires = "output", value_delimiter = ',')]
    prefabs: Vec<String>,
    /// Preview a rectangular tile patch as JSON, @file or - for stdin.
    #[arg(long, requires = "output")]
    patch: Option<String>,
    /// Embed the source map as CBOR in the SVG output.
    #[arg(long, requires = "output")]
    embed_map: bool,
}

impl ViewOutput {
    fn prepare(&self, fields: &mut MapFields) -> Result<Option<MapFile>> {
        let Some(path) = &self.output else {
            return Ok(None);
        };
        dst_assets::io::check_output(path, self.overwrite)?;
        if path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cbor"))
        {
            ensure!(
                self.drawing == Drawing::default(),
                "drawing options require PNG, WebP or SVG output"
            );
            return Ok(Some(MapFile {
                path: path.clone(),
                image: None,
                overwrite: self.overwrite,
            }));
        }
        self.drawing
            .prepare(path.clone(), fields, self.overwrite)
            .map(Some)
    }

    fn write(&self, map: MapView, file: Option<MapFile>, compact: bool) -> Result<()> {
        if let Some(file) = file {
            file.write(&map)?;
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
    #[arg(long, value_parser = super::parse_enum::<seeds::TaskSet>)]
    task_set: Option<seeds::TaskSet>,
    #[arg(long, value_parser = super::parse_enum::<seeds::StartingVariety>)]
    starting_variety: Option<seeds::StartingVariety>,
}

impl VanillaOptions {
    fn selection<T: Serialize>(
        self,
        compact: bool,
        select: fn(u32, seeds::SelectionOptions) -> crate::Result<T>,
    ) -> Result<()> {
        let options = seeds::SelectionOptions {
            task_set: self.task_set.unwrap_or_default(),
            starting_variety: self.starting_variety.unwrap_or_default(),
        };
        super::emit(&select(self.seed, options)?, compact)
    }
}

#[derive(Serialize)]
struct MapSummary {
    origin: maps::MapOrigin,
    width: u32,
    height: u32,
    tile_names: BTreeMap<u16, String>,
}

fn summary(map: MapView) -> MapSummary {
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
    snapshots: Vec<crate::saves::SnapshotRef>,
}

struct MapFile {
    path: PathBuf,
    image: Option<(ImageFormat, RenderOptions)>,
    overwrite: bool,
}

impl MapFile {
    fn write(&self, map: &MapView) -> Result<()> {
        let bytes = match &self.image {
            Some((format, options)) => map.render(*format, options)?,
            None => map.to_cbor()?,
        };
        dst_assets::io::write_atomic(&self.path, &bytes, self.overwrite)
            .with_context(|| format!("write map {}", self.path.display()))
    }
}

impl Drawing {
    fn prepare(&self, path: PathBuf, fields: &mut MapFields, overwrite: bool) -> Result<MapFile> {
        let format = path
            .extension()
            .and_then(|s| s.to_str())
            .context("image output must end in .png, .webp or .svg")?
            .parse()?;
        // A full-map patch can exceed the room RPC envelope's size.
        let patch = self
            .patch
            .as_deref()
            .map(|source| {
                super::read_input(source, |reader| {
                    let bytes = crate::files::read_bounded(
                        reader,
                        dst_worldgen::MAX_SAVE_BYTES as u64,
                        "tile patch exceeds the file size limit",
                    )?;
                    Ok(serde_json::from_slice(&bytes)?)
                })
            })
            .transpose()?;
        let options = RenderOptions {
            scale: self.scale,
            layers: self.layers.as_ref().map(|v| v.iter().copied().collect()),
            exclude: self.exclude.iter().copied().collect(),
            prefabs: self.prefabs.iter().cloned().collect(),
            patch,
            embed_map: self.embed_map,
        };
        dst_worldgen::validate_render_options(format, &options)?;
        options.select_fields(fields);
        Ok(MapFile {
            path,
            image: Some((format, options)),
            overwrite,
        })
    }
}

fn generation_details(path: &Path, bytes: &[u8]) -> Result<serde_json::Value> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let companion = RoomReader::open(parent)?
        .read_optional_text(
            path.with_extension("meta")
                .file_name()
                .context("missing filename")?,
        )?
        .as_deref()
        .map(crate::lua::parse_return_table)
        .transpose()?;
    let payload = crate::saves::klei::payload(bytes)?;
    let mut world = GeneratedWorld::from_bytes(&payload)?;
    let meta = world
        .fields
        .remove("meta")
        .context("missing meta")?
        .json()?;
    let network = world
        .fields
        .remove("world_network")
        .context("missing world_network")?
        .json()?;
    let season = network
        .pointer("/persistdata/seasons/season")
        .context("missing initial season")?;
    let Some(WorldValue::Table(mut map)) = world.fields.remove("map") else {
        anyhow::bail!("missing map");
    };
    let Some(WorldValue::Table(mut topology)) = map.remove(&WorldKey::Name("topology".into()))
    else {
        anyhow::bail!("missing map.topology");
    };
    let overrides = topology
        .remove(&WorldKey::Name("overrides".into()))
        .context("missing map.topology.overrides")?
        .json()?;
    let mut details = serde_json::json!({
        "meta": meta, "season": season, "overrides": overrides, "companion": companion,
    });
    for name in ["name", "prefab", "width", "height"] {
        if let Some(value) = map.remove(&WorldKey::Name(name.into())) {
            details[name] = value.json()?;
        }
    }
    Ok(details)
}

pub(super) async fn run(args: Arguments, compact: bool) -> Result<()> {
    let mut fields: MapFields = super::input(&args.fields)?;
    match args.command {
        Command::Read { source, view } => {
            let file = view.prepare(&mut fields)?;
            let map = source.read(fields).await?;
            tokio::task::spawn_blocking(move || view.write(map, file, compact)).await?
        }
        Command::Render {
            source,
            output,
            overwrite,
            drawing,
        } => {
            super::json_path(&output)?;
            dst_assets::io::check_output(&output, overwrite)?;
            let file = drawing.prepare(output, &mut fields, overwrite)?;
            let map = source.read(fields).await?;
            let receipt = tokio::task::spawn_blocking(move || {
                file.write(&map)
                    .map(|()| RenderReceipt { output: file.path })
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
            let mut projection = if region.is_some() {
                MapFields::terrain()
            } else {
                fields.clone()
            };
            projection.layers.get_or_insert_default();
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
        Command::CompareGenerated {
            left,
            right,
            details,
        } => {
            let left_bytes = maps::read_world_bytes(&left)?;
            let right_bytes = maps::read_world_bytes(&right)?;
            let mut report =
                serde_json::to_value(maps::compare_generated(&left_bytes, &right_bytes)?)?;
            if details {
                report["left"] = generation_details(&left, &left_bytes)?;
                report["right"] = generation_details(&right, &right_bytes)?;
            }
            super::emit(&report, compact)
        }
        Command::Refresh {
            room,
            timeout,
            snapshots,
        } => {
            super::until_signal("map refresh", async {
                let maps = maps::refresh_room(
                    room,
                    fields,
                    crate::model::positive_duration("timeout", timeout)?,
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
            let selected: Vec<crate::saves::SnapshotRef> = super::input(&selected)?;
            let save = crate::saves::Save::open(room).await?;
            let export = crate::worldgen_batch::GenerationBatch::single(move |cancel| {
                save.export_snapshots_with(&selected, &destination, &cancel)?;
                Ok(ExportReceipt {
                    path: destination,
                    snapshots: selected,
                })
            });
            jobs::consume(export, compact, |_, receipt| {
                receipt.map(SortedKeys).map(Some)
            })
            .await
        }
        Command::Generate(job) => job.run(fields, compact).await,
        Command::GenerateMany(jobs) => jobs.run(fields).await,
        Command::GenerateSurface(options) => {
            options
                .run(fields, compact, maps::GenerateOptions::surface)
                .await
        }
        Command::GenerateCave(options) => {
            options
                .run(fields, compact, maps::GenerateOptions::cave)
                .await
        }
        Command::Seeds(command) => command.run(fields, compact).await,
    }
}

impl SeedCommand {
    async fn run(self, fields: MapFields, compact: bool) -> Result<()> {
        match self {
            Self::SurfaceStory { seed } => {
                super::emit(&dst_worldgen::vanilla::story::surface_story(seed)?, compact)
            }
            Self::CaveStory { seed } => {
                super::emit(&dst_worldgen::vanilla::story::cave_story(seed)?, compact)
            }
            Self::SurfaceRoads { seed } => {
                super::emit(&dst_worldgen::vanilla::story::surface_roads(seed)?, compact)
            }
            Self::SurfaceSites { seed } => {
                super::emit(&crate::worldgen::surface_sites(seed, || Ok(()))?, compact)
            }
            Self::Preview(Terrain {
                seed,
                location,
                stage,
                view,
            }) => {
                let mut options = seeds::PreviewOptions {
                    location,
                    fields,
                    stage: stage.unwrap_or_default(),
                };
                let file = view.prepare(&mut options.fields)?;
                tokio::task::spawn_blocking(move || {
                    view.write(
                        seeds::preview_with(seed, options)?.into_inner(),
                        file,
                        compact,
                    )
                })
                .await?
            }
            Self::Search(search) => search.run().await,
            Self::ChooseTasks(options) => options.selection(compact, seeds::choose_tasks_with),
            Self::ChooseLayouts(options) => options.selection(compact, seeds::choose_layouts_with),
        }
    }
}

//! Offline game asset inspection, extraction, lookup, rendering, and bidirectional conversion.

use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use hex::FromHex;
use serde_json::json;

use dst_assets::io::{MAX_ENTRY_BYTES, check_output, read_bounded_file, safe_join, write_atomic};

use super::parse_enum;
use crate::{
    assets::{
        AlphaMode, AnimRenderOptions, AnimSet, AssetStore, AtlasPackOptions, AudioEncoding,
        AudioFormat, BitmapFormat, Canvas, CatalogKind, Error, ExtractOptions, Facing, Frame,
        FsbBank, KtexDecodeOptions, KtexEncodeOptions, ListFilter, PixelFormat, RenderFormat,
        RenderOptions, RenderVariant, bitmap_to_ktex, decode_atlas_texture, inspect_anim,
        inspect_fsb, inspect_ktex, ktex_to_bitmap, pack_atlas, parse_atlas, slice_atlas_element,
    },
    output::emit,
};

#[derive(Args)]
pub(super) struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct TableArgs {
    source: PathBuf,
    /// Select one entry by its script key.
    key: Option<String>,
}

impl TableArgs {
    fn emit<T: serde::Serialize>(
        &self,
        entries: &BTreeMap<String, T>,
        compact: bool,
    ) -> Result<()> {
        match &self.key {
            Some(key) => {
                let entry = entries
                    .get(key)
                    .or_else(|| entries.get(&key.trim().to_ascii_lowercase()))
                    .ok_or_else(|| Error::NotFound(key.clone()))?;
                emit(entry, compact)
            }
            None => emit(entries, compact),
        }
    }
}

#[derive(Args)]
struct FilterArgs {
    #[arg(long)]
    prefix: Option<String>,
    #[arg(long)]
    glob: Option<String>,
    #[arg(long, alias = "ext")]
    extension: Option<String>,
    #[arg(long)]
    limit: Option<usize>,
}

impl From<FilterArgs> for ListFilter {
    fn from(value: FilterArgs) -> Self {
        Self {
            prefix: value.prefix,
            glob: value.glob,
            extension: value.extension,
            limit: value.limit,
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Inspect a DST install root, data/, databundles/, scripts/ dir, or .zip archive.
    Info { source: PathBuf },
    /// List logical asset paths inside a DST asset source.
    List {
        source: PathBuf,
        #[command(flatten)]
        filter: FilterArgs,
    },
    /// Read a raw asset entry to stdout or --output.
    Cat {
        source: PathBuf,
        path: String,
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long)]
        overwrite: bool,
    },
    /// Extract filtered assets, optionally decoding .tex files and slicing .xml atlases.
    /// For clean vanilla Lua script snapshots, see `dst-server scripts extract`.
    Extract {
        source: PathBuf,
        destination: PathBuf,
        #[command(flatten)]
        filter: FilterArgs,
        #[arg(long)]
        overwrite: bool,
        #[arg(long)]
        convert_tex: bool,
        #[arg(long)]
        slice_atlases: bool,
        /// Select the bitmap format for converted textures and sprites.
        #[arg(
            long,
            value_name = "png|webp",
            default_value = "png",
            value_parser = parse_enum::<BitmapFormat>
        )]
        format: BitmapFormat,
    },
    /// Read crafting recipes and ingredient costs.
    Recipes(TableArgs),
    /// Read the technology tree or list stations meeting one requirement.
    TechTree {
        source: PathBuf,
        tech: Option<String>,
    },
    /// Read loot tables and independent or weighted rolls.
    Loot(TableArgs),
    /// Read character skins, item skins, survivor clothing, and beefalo clothing.
    Skins(TableArgs),
    /// Emit the indexed catalog of characters, scrapbook entries, skins, and loading screens.
    Catalog {
        source: PathBuf,
        /// Filter by catalog kind: character, scrapbook, skin, or loading_screen.
        #[arg(long, value_parser = parse_enum::<CatalogKind>)]
        kind: Option<CatalogKind>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Search catalog entries by key, English name, or Chinese name.
    Search {
        source: PathBuf,
        query: String,
        /// Filter by catalog kind: character, scrapbook, skin, or loading_screen.
        #[arg(long, value_parser = parse_enum::<CatalogKind>)]
        kind: Option<CatalogKind>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Render a portrait, inventory icon, loading screen, or animation.
    Render {
        source: PathBuf,
        key: String,
        /// Select auto, portrait, icon, anim, or loading.
        #[arg(long, default_value = "auto", value_parser = parse_enum::<RenderVariant>)]
        variant: RenderVariant,
        /// Render a specific skin state, such as ghost_skin.
        #[arg(long)]
        state: Option<String>,
        #[command(flatten)]
        render: RenderArgs,
    },
    /// Inspect KTEX textures or convert between .tex and PNG or WebP.
    #[command(subcommand)]
    Tex(TexCommand),
    /// Inspect, slice, or pack Klei Atlas sprite sheets.
    #[command(subcommand)]
    Atlas(AtlasCommand),
    /// Inspect or render Klei 2D skeletal animations (build.bin + anim.bin ZIPs).
    #[command(subcommand)]
    Anim(AnimCommand),
    /// Inspect, unpack, or transcode FMOD FSB5 sound banks to WAV or Ogg Opus.
    #[command(subcommand)]
    Audio(AudioCommand),
    /// Query or search GNU gettext (.po / .pot) localization strings.
    Strings {
        source: PathBuf,
        #[arg(long, default_value = "chinese_s")]
        locale: String,
        /// Exact msgctxt key lookup.
        #[arg(long, conflicts_with_all = ["query", "prefix"])]
        key: Option<String>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

#[derive(Args)]
struct RenderArgs {
    /// Write PNG (.png), lossless WebP (.webp), APNG (.apng), or animated GIF (.gif).
    /// .apng and .gif imply --frame all.
    #[arg(long)]
    output: PathBuf,
    /// Select an animation clip by name.
    #[arg(long)]
    clip: Option<String>,
    /// Render a zero-based frame (default 0) or use all for APNG, animated WebP, or GIF.
    #[arg(long, value_name = "INDEX|all")]
    frame: Option<Frame>,
    /// Choose native size, automatic sizing, or an explicit width and height in pixels.
    #[arg(long, value_name = "native|auto|WxH", default_value = "native")]
    canvas: Canvas,
    /// Composite over a solid RGB backdrop (R,G,B or #RRGGBB).
    #[arg(long)]
    backdrop: Option<String>,
    #[arg(long)]
    overwrite: bool,
}

impl RenderArgs {
    fn prepare(&self) -> Result<(RenderFormat, Frame)> {
        check_output(&self.output, self.overwrite)?;
        let ext = self
            .output
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("png") => Ok((RenderFormat::Png, self.frame.unwrap_or_default())),
            Some("webp") => Ok((RenderFormat::WebP, self.frame.unwrap_or_default())),
            Some(ext @ ("apng" | "gif")) => {
                ensure!(
                    self.frame.is_none_or(|frame| frame == Frame::All),
                    ".{ext} output requires --frame all"
                );
                let format = if ext == "gif" {
                    RenderFormat::Gif
                } else {
                    RenderFormat::Png
                };
                Ok((format, Frame::All))
            }
            _ => bail!("render output must end in .png, .webp, .apng, or .gif"),
        }
    }
}

#[derive(Args)]
struct DecodeArgs {
    #[arg(long, default_value_t = 0)]
    mipmap: usize,
    /// Choose unpremultiply or premultiplied for alpha handling.
    #[arg(long, default_value = "unpremultiply")]
    alpha: String,
    /// Composite over a solid RGB backdrop (R,G,B or #RRGGBB).
    #[arg(long)]
    backdrop: Option<String>,
    #[arg(long)]
    no_flip_y: bool,
}

#[derive(Args)]
struct EncodeArgs {
    /// Set the .tex pixel format to dxt1, dxt3, dxt5 (default), rgba8, or rgb8.
    #[arg(long, default_value = "dxt5", value_parser = parse_enum::<PixelFormat>)]
    format: PixelFormat,
    #[arg(long)]
    no_mipmaps: bool,
    #[arg(long)]
    no_premultiply: bool,
    #[arg(long)]
    no_flip_y: bool,
}

#[derive(Subcommand)]
enum TexCommand {
    /// Print KTEX header and mipmap metadata.
    Info { input: PathBuf },
    /// Decode a KTEX texture to PNG (.png) or lossless WebP (.webp).
    Decode {
        input: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[command(flatten)]
        decode: DecodeArgs,
        #[arg(long)]
        overwrite: bool,
    },
    /// Encode a PNG or WebP image as a KTEX texture.
    Encode {
        input: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[command(flatten)]
        encode: EncodeArgs,
        #[arg(long)]
        overwrite: bool,
    },
}

#[derive(Subcommand)]
enum AtlasCommand {
    /// Parse a Klei `<Atlas>` XML file and print its elements.
    Info { xml: PathBuf },
    /// Slice an atlas into a directory or use --element for one .png or .webp file.
    Slice {
        xml: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        tex: Option<PathBuf>,
        #[arg(long)]
        element: Option<String>,
        /// Select the bitmap format for directory output.
        #[arg(
            long,
            conflicts_with = "element",
            value_name = "png|webp",
            default_value = "png",
            value_parser = parse_enum::<BitmapFormat>
        )]
        format: BitmapFormat,
        #[command(flatten)]
        decode: DecodeArgs,
        #[arg(long)]
        overwrite: bool,
    },
    /// Pack PNG or WebP sprites into a power-of-two Klei Atlas.
    Pack {
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        #[arg(long)]
        output_xml: PathBuf,
        /// Select the texture format by filename (.tex, .png, or .webp).
        #[arg(long)]
        output_tex: PathBuf,
        #[arg(long, default_value_t = 4096)]
        max_size: u32,
        #[arg(long, default_value_t = 4)]
        padding: u32,
        #[arg(long)]
        no_inset: bool,
        #[command(flatten)]
        encode: EncodeArgs,
        #[arg(long)]
        overwrite: bool,
    },
}

#[derive(Subcommand)]
enum AnimCommand {
    /// Inspect symbols, atlases, and clips inside build/anim ZIP archives.
    Inspect {
        build_zip: PathBuf,
        #[arg(long)]
        anim_zip: Option<PathBuf>,
    },
    /// Render one pose or an entire animation clip.
    Render(Box<AnimRenderArgs>),
}

#[derive(Subcommand)]
enum AudioCommand {
    /// Inspect an FSB5 sound bank's codec and subsound table.
    Inspect {
        /// Path to a standalone .fsb file, or a DST install/data/zip source with --bank.
        input: PathBuf,
        /// Sound bank name or logical path inside a DST asset source (e.g. wendy or sound/wendy.fsb).
        #[arg(long)]
        bank: Option<String>,
    },
    /// Extract all subsounds into a directory, or transcode one subsound with --index or --name.
    Extract {
        /// Path to a standalone .fsb file, or a DST install/data/zip source with --bank.
        input: PathBuf,
        /// Output directory (bank unpack) or .wav / .opus file (single subsound).
        #[arg(long)]
        output: PathBuf,
        /// Sound bank name or logical path inside a DST asset source.
        #[arg(long)]
        bank: Option<String>,
        /// Zero-based subsound index to transcode to a single output file.
        #[arg(long, conflicts_with = "name")]
        index: Option<usize>,
        /// Subsound name to transcode to a single output file.
        #[arg(long, conflicts_with = "index")]
        name: Option<String>,
        /// Output format for directory extraction (`wav` or `opus`).
        #[arg(
            long,
            conflicts_with_all = ["index", "name"],
            value_name = "wav|opus",
            default_value = "wav",
            value_parser = parse_enum::<AudioFormat>
        )]
        format: AudioFormat,
        /// Opus target bitrate in bits/sec (6000..=510000); rejected for WAV output.
        #[arg(long)]
        bitrate: Option<u32>,
        #[arg(long)]
        overwrite: bool,
    },
}

#[derive(Args)]
struct AnimRenderArgs {
    build_zip: PathBuf,
    #[arg(long)]
    anim_zip: Option<PathBuf>,
    /// External .dyn (or texture .zip) pack; defaults to a sibling <build>.dyn if present.
    #[arg(long, alias = "dyn")]
    textures: Option<PathBuf>,
    #[arg(long)]
    bank: Option<String>,
    #[command(flatten)]
    render: RenderArgs,
    /// Face right, up, left, down, up_right, up_left, down_right, down_left, or any.
    #[arg(long, default_value = "down", value_parser = parse_enum::<Facing>)]
    facing: Facing,
    #[arg(long, default_value_t = 1.0)]
    scale: f32,
    #[arg(long, default_value_t = 16)]
    padding: u32,
    #[arg(long, alias = "hide")]
    hide_layer: Vec<String>,
    #[arg(long)]
    hide_symbol: Vec<String>,
}

fn write_file(output: &Path, bytes: &[u8], overwrite: bool) -> Result<serde_json::Value> {
    super::json_path(output)?;
    write_atomic(output, bytes, overwrite)?;
    Ok(json!({"output": output, "bytes": bytes.len()}))
}

fn read_input(path: &Path) -> Result<Vec<u8>> {
    Ok(read_bounded_file(path, MAX_ENTRY_BYTES)?)
}

fn read_anim_inputs(
    build_zip: &Path,
    anim_zip: Option<&Path>,
) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
    let build = read_input(build_zip)?;
    let anim = anim_zip.map(read_input).transpose()?;
    Ok((build, anim))
}

fn normalized_parent(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn atlas_texture(xml: &Path, texture: &str) -> PathBuf {
    let dir = normalized_parent(xml);
    let rooted = texture.strip_prefix("data/");
    let path = rooted.unwrap_or(texture);
    let direct = dir.join(path);
    if rooted.is_none() && (!path.contains('/') || direct.is_file()) {
        return direct;
    }
    if let Some(data) = dir.ancestors().find(|p| p.ends_with("data")) {
        return data.join(path);
    }
    // Extracted files may retain the directory layout without the data/ root.
    for (end, _) in path.rmatch_indices('/') {
        if dir.ends_with(&path[..end]) {
            return dir.join(&path[end + 1..]);
        }
    }
    direct
}

fn parse_backdrop(raw: &str) -> Result<[u8; 3]> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        return <[u8; 3]>::from_hex(hex).context("backdrop hex color must be #RRGGBB");
    }
    let parts: Vec<&str> = trimmed.split(',').collect();
    if parts.len() != 3 {
        bail!("backdrop must be R,G,B or #RRGGBB");
    }
    Ok([
        parts[0].trim().parse::<u8>().context("invalid red")?,
        parts[1].trim().parse::<u8>().context("invalid green")?,
        parts[2].trim().parse::<u8>().context("invalid blue")?,
    ])
}

impl DecodeArgs {
    fn options(&self) -> Result<KtexDecodeOptions> {
        let background = self.backdrop.as_deref().map(parse_backdrop).transpose()?;
        Ok(KtexDecodeOptions {
            mipmap: self.mipmap,
            alpha: AlphaMode::parse(&self.alpha, background)?,
            flip_y: !self.no_flip_y,
        })
    }
}

impl EncodeArgs {
    fn options(&self) -> KtexEncodeOptions {
        KtexEncodeOptions {
            format: self.format,
            generate_mipmaps: !self.no_mipmaps,
            premultiply_alpha: !self.no_premultiply,
            flip_y: !self.no_flip_y,
        }
    }
}

pub(super) async fn run(arguments: Arguments, compact: bool) -> Result<()> {
    tokio::task::spawn_blocking(move || run_sync(arguments, compact)).await??;
    Ok(())
}

fn run_sync(arguments: Arguments, compact: bool) -> Result<()> {
    match arguments.command {
        Command::Info { source } => {
            let store = AssetStore::open(&source)?;
            emit(&store.info(), compact)?;
        }
        Command::List { source, filter } => {
            let store = AssetStore::open(&source)?;
            emit(&store.list(&filter.into()), compact)?;
        }
        Command::Cat {
            source,
            path,
            output,
            overwrite,
        } => {
            let store = AssetStore::open(&source)?;
            let bytes = store.read(&path)?;
            if let Some(dest) = output {
                emit(&write_file(&dest, &bytes, overwrite)?, compact)?;
            } else {
                std::io::stdout().lock().write_all(&bytes)?;
            }
        }
        Command::Extract {
            source,
            destination,
            filter,
            overwrite,
            convert_tex,
            slice_atlases,
            format,
        } => {
            super::json_path(&destination)?;
            let store = AssetStore::open(&source)?;
            let report = store.extract(
                &destination,
                &ExtractOptions {
                    filter: filter.into(),
                    overwrite,
                    convert_tex,
                    slice_atlases,
                    format,
                },
            )?;
            emit(&report, compact)?;
        }
        Command::Recipes(args) => {
            args.emit(AssetStore::open(&args.source)?.read_recipes()?, compact)?
        }
        Command::TechTree { source, tech } => {
            let store = AssetStore::open(source)?;
            let tree = store.read_tech_tree()?;
            match tech {
                Some(key) => emit(&tree.stations_for(&key)?, compact)?,
                None => emit(tree, compact)?,
            }
        }
        Command::Loot(args) => {
            args.emit(AssetStore::open(&args.source)?.read_loot_tables()?, compact)?
        }
        Command::Skins(args) => {
            args.emit(AssetStore::open(&args.source)?.read_skins()?, compact)?
        }
        Command::Catalog {
            source,
            kind,
            limit,
        } => {
            let store = AssetStore::open(&source)?;
            let catalog = store.catalog()?;
            let mut entries: Vec<_> = catalog
                .entries
                .iter()
                .filter(|e| kind.is_none_or(|k| e.kind == k))
                .collect();
            if let Some(max) = limit {
                entries.truncate(max);
            }
            emit(
                &json!({
                    "build_version": catalog.build_version,
                    "entries": entries,
                }),
                compact,
            )?;
        }
        Command::Search {
            source,
            query,
            kind,
            limit,
        } => {
            let store = AssetStore::open(&source)?;
            let hits = store.search(&query, kind, limit)?;
            emit(&hits, compact)?;
        }
        Command::Render {
            source,
            key,
            variant,
            state,
            render,
        } => {
            let (format, frame) = render.prepare()?;
            let opts = RenderOptions {
                variant,
                state,
                clip: render.clip,
                format,
                frame,
                canvas: render.canvas,
                backdrop: render.backdrop.as_deref().map(parse_backdrop).transpose()?,
            };
            let store = AssetStore::open(&source)?;
            let bytes = store.render_with(&key, &opts)?;
            let mut report = write_file(&render.output, &bytes, render.overwrite)?;
            report["key"] = key.into();
            emit(&report, compact)?;
        }
        Command::Tex(cmd) => run_tex(cmd, compact)?,
        Command::Atlas(cmd) => run_atlas(cmd, compact)?,
        Command::Anim(cmd) => run_anim(cmd, compact)?,
        Command::Audio(cmd) => run_audio(cmd, compact)?,
        Command::Strings {
            source,
            locale,
            key,
            query,
            prefix,
            limit,
        } => {
            let store = AssetStore::open(&source)?;
            let po = store.read_po(&locale)?;
            if let Some(ctx) = key {
                let Some(entry) = po.get(&ctx) else {
                    return Err(Error::NotFound(ctx).into());
                };
                emit(entry, compact)?;
            } else {
                let hits = po.search(query.as_deref().unwrap_or(""), prefix.as_deref(), limit);
                emit(&hits, compact)?;
            }
        }
    }
    Ok(())
}

fn run_tex(cmd: TexCommand, compact: bool) -> Result<()> {
    match cmd {
        TexCommand::Info { input } => {
            emit(&inspect_ktex(&read_input(&input)?)?, compact)?;
        }
        TexCommand::Decode {
            input,
            output,
            decode,
            overwrite,
        } => {
            let format = BitmapFormat::from_path(&output)?;
            let opts = decode.options()?;
            let bytes = ktex_to_bitmap(&read_input(&input)?, &opts, format)?;
            emit(&write_file(&output, &bytes, overwrite)?, compact)?;
        }
        TexCommand::Encode {
            input,
            output,
            encode,
            overwrite,
        } => {
            let ktex = bitmap_to_ktex(&read_input(&input)?, &encode.options())?;
            emit(&write_file(&output, &ktex, overwrite)?, compact)?;
        }
    }
    Ok(())
}

fn run_atlas(cmd: AtlasCommand, compact: bool) -> Result<()> {
    match cmd {
        AtlasCommand::Info { xml } => {
            let text = String::from_utf8(read_input(&xml)?)?;
            emit(&parse_atlas(&text)?, compact)?;
        }
        AtlasCommand::Slice {
            xml,
            output,
            tex,
            element,
            format,
            decode,
            overwrite,
        } => {
            let format = if element.is_some() {
                BitmapFormat::from_path(&output)?
            } else {
                super::json_path(&output)?;
                format
            };
            let opts = decode.options()?;
            let xml = std::path::absolute(xml)?;
            let text = String::from_utf8(read_input(&xml)?)?;
            let atlas = parse_atlas(&text)?;
            let tex_path = tex.unwrap_or_else(|| atlas_texture(&xml, &atlas.texture));
            let decoded = decode_atlas_texture(&read_input(&tex_path)?, &opts)?;
            if let Some(el) = element {
                let bytes = slice_atlas_element(&atlas, &decoded, &el, format)?;
                emit(&write_file(&output, &bytes, overwrite)?, compact)?;
            } else {
                let files = atlas.sprite_filenames(format)?;
                for file in &files {
                    check_output(&safe_join(&output, file)?, overwrite)?;
                }
                for (el, file) in atlas.elements.iter().zip(files) {
                    let dest = safe_join(&output, &file)?;
                    write_atomic(&dest, &el.encode(&decoded, format)?, overwrite)?;
                }
                emit(
                    &json!({"output": output, "sprites": atlas.elements.len()}),
                    compact,
                )?;
            }
        }
        AtlasCommand::Pack {
            inputs,
            output_xml,
            output_tex,
            max_size,
            padding,
            no_inset,
            encode,
            overwrite,
        } => {
            super::json_path(&output_xml)?;
            super::json_path(&output_tex)?;
            ensure!(
                normalized_parent(&output_xml) == normalized_parent(&output_tex)
                    && output_xml.file_name() != output_tex.file_name(),
                "atlas XML and texture must be different files in the same directory"
            );
            check_output(&output_xml, overwrite)?;
            check_output(&output_tex, overwrite)?;
            let tex_name = output_tex
                .file_name()
                .and_then(|n| n.to_str())
                .context("output_tex must have a UTF-8 filename")?;
            ensure!(
                inputs.len() <= AtlasPackOptions::MAX_ELEMENTS,
                "too many atlas elements"
            );
            let mut remaining = AtlasPackOptions::MAX_INPUT_BYTES as u64;
            let mut pairs = Vec::with_capacity(inputs.len());
            for path in inputs {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .context("input sprite must have a UTF-8 filename")?;
                let data = read_bounded_file(&path, remaining.min(MAX_ENTRY_BYTES))?;
                remaining -= data.len() as u64;
                pairs.push((format!("{stem}.tex"), data));
            }
            let packed = pack_atlas(
                &pairs,
                tex_name,
                &AtlasPackOptions {
                    max_size,
                    padding,
                    half_texel_inset: !no_inset,
                    ktex: encode.options(),
                },
            )?;
            write_atomic(&output_xml, packed.xml.as_bytes(), overwrite)?;
            write_atomic(&output_tex, &packed.image_bytes, overwrite)?;
            emit(
                &json!({
                    "xml": output_xml,
                    "texture": output_tex,
                    "width": packed.width,
                    "height": packed.height,
                    "elements": packed.atlas.elements.len(),
                }),
                compact,
            )?;
        }
    }
    Ok(())
}

fn run_anim(cmd: AnimCommand, compact: bool) -> Result<()> {
    match cmd {
        AnimCommand::Inspect {
            build_zip,
            anim_zip,
        } => {
            let (build_bytes, anim_bytes) = read_anim_inputs(&build_zip, anim_zip.as_deref())?;
            emit(&inspect_anim(&build_bytes, anim_bytes.as_deref())?, compact)?;
        }
        AnimCommand::Render(args) => {
            let AnimRenderArgs {
                build_zip,
                anim_zip,
                textures,
                bank,
                render,
                facing,
                scale,
                padding,
                hide_layer,
                hide_symbol,
            } = *args;
            let (format, frame) = render.prepare()?;
            let backdrop = render.backdrop.as_deref().map(parse_backdrop).transpose()?;
            let (build_bytes, anim_bytes) = read_anim_inputs(&build_zip, anim_zip.as_deref())?;
            let set = AnimSet::load_with_textures(&build_bytes, anim_bytes.as_deref(), || {
                let sibling = build_zip.with_extension("dyn");
                let path = textures.as_deref().unwrap_or(&sibling);
                match read_bounded_file(path, MAX_ENTRY_BYTES) {
                    Ok(bytes) => Ok(Some(Cow::Owned(bytes))),
                    Err(Error::NotFound(_)) if textures.is_none() => Ok(None),
                    Err(err) => Err(err),
                }
            })?;
            let bytes = set.render(&AnimRenderOptions {
                clip: render.clip,
                bank,
                format,
                frame,
                canvas: render.canvas,
                facing,
                scale,
                padding,
                backdrop,
                hide_layers: hide_layer,
                hide_symbols: hide_symbol,
                ..AnimRenderOptions::default()
            })?;
            emit(
                &write_file(&render.output, &bytes, render.overwrite)?,
                compact,
            )?;
        }
    }
    Ok(())
}

fn run_audio(cmd: AudioCommand, compact: bool) -> Result<()> {
    match cmd {
        AudioCommand::Inspect { input, bank } => {
            let info = match bank {
                Some(bank) => AssetStore::open(&input)?.inspect_audio(&bank)?,
                None => inspect_fsb(&read_input(&input)?)?,
            };
            emit(&info, compact)?;
        }
        AudioCommand::Extract {
            input,
            output,
            bank,
            index,
            name,
            format,
            bitrate,
            overwrite,
        } => {
            let single = index.is_some() || name.is_some();
            let resolved_format = if single {
                AudioFormat::from_path(&output)?
            } else {
                format
            };
            let encoding = AudioEncoding::new(resolved_format, bitrate)?;
            super::json_path(&output)?;
            if single {
                check_output(&output, overwrite)?;
            }

            let fsb = match bank {
                Some(bank) => AssetStore::open(&input)?.open_fsb(&bank)?,
                None => FsbBank::open(&input)?,
            };
            if single {
                let resolved = match (index, name.as_deref()) {
                    (Some(i), None) => fsb.resolve(i)?,
                    (None, Some(n)) => fsb.resolve(n)?,
                    _ => unreachable!(),
                };
                let bytes = fsb.transcode(resolved, encoding)?;
                let mut report = write_file(&output, &bytes, overwrite)?;
                report["format"] = serde_json::to_value(resolved_format)?;
                report["index"] = resolved.into();
                report["name"] = serde_json::to_value(&fsb.info().subsounds[resolved].name)?;
                emit(&report, compact)?;
            } else {
                let report = fsb.extract_to(&output, encoding, overwrite)?;
                emit(&report, compact)?;
            }
        }
    }
    Ok(())
}

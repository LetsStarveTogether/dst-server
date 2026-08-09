//! Klei `BILD` v6 + `ANIM` v4 2D skeletal animation parser and pure-Rust renderer.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use serde::{Deserialize, Serialize};

use crate::{
    Canvas, Error, RenderFormat, Result, RgbaImage,
    bitmap::{Layout, encode_animation},
    encode_bitmap,
    ktex::AlphaMode,
};

mod binary;
#[cfg(test)]
pub(crate) use binary::encode_dyn;
use binary::{AnimClip, AnimElement, AnimFrame, AnimZip, BuildFrame};
pub(crate) use binary::{AnimData, BuildData, scan_anim_zip_clips};

/// A build ZIP paired with an optional external `.dyn` (or plain ZIP) texture pack.
#[derive(Debug, Clone, Copy)]
pub struct BuildArchive<'a> {
    pub zip: &'a [u8],
    pub textures: Option<&'a [u8]>,
}

impl<'a> BuildArchive<'a> {
    pub const fn zip(zip: &'a [u8]) -> Self {
        Self {
            zip,
            textures: None,
        }
    }

    pub const fn with_textures(zip: &'a [u8], textures: &'a [u8]) -> Self {
        Self {
            zip,
            textures: Some(textures),
        }
    }

    fn load(self, include_animation: bool) -> Result<(BuildData, Option<AnimData>)> {
        load_build(self.zip, include_animation, || {
            Ok(self.textures.map(Cow::Borrowed))
        })
    }
}

const MAX_RENDER_TRIS: usize = 512_000;
const MAX_PADDING: u32 = 2048;

/// Klei's `smallhash` (case-insensitive SDBM hash) used for symbol, folder, bank, and event names.
pub fn smallhash(name: &str) -> u32 {
    let mut h = 0u32;
    for byte in name.bytes() {
        let lower = byte.to_ascii_lowercase();
        h = h.wrapping_mul(0x1_003F).wrapping_add(u32::from(lower));
    }
    h
}

/// Klei facing enum (`FACING_*` in `constants.lua`), mapped to `ANIM` clip facing bitmasks (`1 << id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Facing {
    Right,
    Up,
    Left,
    #[default]
    Down,
    UpRight,
    UpLeft,
    DownRight,
    DownLeft,
    Any,
}

impl Facing {
    pub fn from_dst_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::Right),
            1 => Some(Self::Up),
            2 => Some(Self::Left),
            3 => Some(Self::Down),
            4 => Some(Self::UpRight),
            5 => Some(Self::UpLeft),
            6 => Some(Self::DownRight),
            7 => Some(Self::DownLeft),
            8 => Some(Self::Any),
            _ => None,
        }
    }

    pub const fn bit(self) -> u8 {
        match self {
            Self::Right => 1 << 0,
            Self::Up => 1 << 1,
            Self::Left => 1 << 2,
            Self::Down => 1 << 3,
            Self::UpRight => 1 << 4,
            Self::UpLeft => 1 << 5,
            Self::DownRight => 1 << 6,
            Self::DownLeft => 1 << 7,
            Self::Any => 0xFF,
        }
    }

    fn mirrored(self, mask: u8) -> bool {
        let right = match self {
            Self::Left => Self::Right,
            Self::UpLeft => Self::UpRight,
            Self::DownLeft => Self::DownRight,
            _ => return false,
        };
        mask == self.bit() | right.bit()
    }

    fn matches_mask(self, mask: u8) -> bool {
        mask == 0 || mask == 0xFF || (mask & self.bit()) != 0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymbolOverride {
    pub target_symbol: String,
    pub source_build: String,
    pub source_symbol: String,
    pub alpha: Option<f32>,
}

/// A zero-based still frame, or the entire clip as a looping animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    rename_all = "lowercase",
    expecting = "a non-negative frame index or \"all\""
)]
pub enum Frame {
    All,
    #[serde(untagged)]
    Index(usize),
}

impl Default for Frame {
    fn default() -> Self {
        Self::Index(0)
    }
}

impl std::str::FromStr for Frame {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "all" => Ok(Self::All),
            _ => s
                .parse()
                .map(Self::Index)
                .map_err(|_| Error::invalid_format("frame must be a non-negative index or all")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnimRenderOptions {
    pub clip: Option<String>,
    pub bank: Option<String>,
    pub frame: Frame,
    pub format: RenderFormat,
    pub canvas: Canvas,
    pub facing: Facing,
    pub scale: f32,
    pub padding: u32,
    pub backdrop: Option<[u8; 3]>,
    pub hide_layers: Vec<String>,
    pub hide_symbols: Vec<String>,
    pub symbol_overrides: Vec<SymbolOverride>,
    pub mult_colour: Option<[f32; 4]>,
    pub symbol_colours: Vec<(String, [f32; 4])>,
}

impl Default for AnimRenderOptions {
    fn default() -> Self {
        Self {
            clip: None,
            bank: None,
            frame: Frame::default(),
            format: RenderFormat::default(),
            canvas: Canvas::default(),
            facing: Facing::Down,
            scale: 1.0,
            padding: 16,
            backdrop: None,
            hide_layers: Vec::new(),
            hide_symbols: Vec::new(),
            symbol_overrides: Vec::new(),
            mult_colour: None,
            symbol_colours: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnimClipInfo {
    pub name: String,
    pub bank: Option<String>,
    pub bank_hash: u32,
    pub facing_mask: u8,
    pub fps: f32,
    pub frame_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnimInfo {
    pub build_name: Option<String>,
    pub atlases: Vec<String>,
    pub symbols: Vec<String>,
    pub clips: Vec<AnimClipInfo>,
}

impl AnimInfo {
    fn from_parts(build: Option<&BuildData>, anim: Option<&AnimData>) -> Self {
        let name = |hash: &u32| {
            anim.and_then(|a| a.hash_names.get(hash))
                .or_else(|| build?.hash_names.get(hash))
                .cloned()
        };
        let mut symbols: Vec<_> = build
            .into_iter()
            .flat_map(|b| b.symbols.keys())
            .map(|hash| name(hash).unwrap_or_else(|| format!("0x{hash:08x}")))
            .collect();
        symbols.sort();
        let clips = anim
            .into_iter()
            .flat_map(|a| &a.clips)
            .map(|clip| AnimClipInfo {
                name: clip.name.clone(),
                bank: name(&clip.root_hash),
                bank_hash: clip.root_hash,
                facing_mask: clip.facing_mask,
                fps: clip.fps,
                frame_count: clip.frames.len(),
            })
            .collect();
        Self {
            build_name: build.map(|b| b.name.clone()),
            atlases: build.map(|b| b.atlases.clone()).unwrap_or_default(),
            symbols,
            clips,
        }
    }
}

struct DrawTri<'a> {
    atlas: &'a RgbaImage,
    p: [(f32, f32); 3],
    uv: [(f32, f32); 3],
    tint: [f32; 4],
}

/// Loaded animation build + atlases + clips, optionally with override and symbol-source builds.
#[derive(Debug, Clone)]
pub struct AnimSet {
    build: BuildData,
    base_build_key: Option<String>,
    anim: Option<AnimData>,
    /// Ordered `AddOverrideBuild` layers (searched in reverse so last-added wins deterministically).
    override_builds: Vec<(String, BuildData)>,
    /// Builds loaded strictly as targets for explicit `SymbolOverride` (never hijack base symbols).
    symbol_builds: HashMap<String, BuildData>,
}

pub(crate) fn load_build<'a>(
    bytes: &[u8],
    include_animation: bool,
    read_external: impl FnOnce() -> Result<Option<Cow<'a, [u8]>>>,
) -> Result<(BuildData, Option<AnimData>)> {
    let mut zip = AnimZip::open(bytes)?;
    let mut build = zip
        .build()?
        .ok_or_else(|| Error::invalid_format("build ZIP missing build.bin"))?;
    let anim = if include_animation {
        zip.animation()?
    } else {
        None
    };
    zip.load_textures(&mut build, read_external)?;
    Ok((build, anim))
}

impl AnimSet {
    /// Load a build and its textures, with optional separate animation data.
    pub fn load(build: BuildArchive<'_>, anim_zip: Option<&[u8]>) -> Result<Self> {
        Self::load_with_textures(build.zip, anim_zip, || {
            Ok(build.textures.map(Cow::Borrowed))
        })
    }

    /// Read an external texture pack only when a texture is absent from the build ZIP.
    pub fn load_with_textures<'a>(
        build_zip: &[u8],
        anim_zip: Option<&[u8]>,
        read_external: impl FnOnce() -> Result<Option<Cow<'a, [u8]>>>,
    ) -> Result<Self> {
        let (build, anim) = load_build(build_zip, anim_zip.is_none(), read_external)?;
        let mut set = Self::from_parts(build, anim);
        if let Some(extra) = anim_zip {
            set.load_animation(extra)?;
        }
        Ok(set)
    }

    pub(crate) fn from_parts(build: BuildData, anim: Option<AnimData>) -> Self {
        Self {
            build,
            base_build_key: None,
            anim,
            override_builds: Vec::new(),
            symbol_builds: HashMap::new(),
        }
    }

    pub(crate) fn has_anim(&self) -> bool {
        self.anim.is_some()
    }

    pub(crate) fn has_clip(&self, bank: Option<&str>, name: Option<&str>) -> bool {
        self.anim
            .as_ref()
            .is_some_and(|anim| anim.has_clip(bank, name))
    }

    pub(crate) fn load_animation(&mut self, bytes: &[u8]) -> Result<()> {
        self.anim = Some(read_animation(bytes)?);
        Ok(())
    }

    pub(crate) fn set_animation(&mut self, anim: AnimData) {
        self.anim = Some(anim);
    }

    /// Record the archive stem of the base build so `SymbolOverride` matching works even when
    /// `build.bin`'s internal name differs from its `.zip` filename.
    pub(crate) fn set_base_build_key(&mut self, name: &str) {
        self.base_build_key = Some(name.to_ascii_lowercase());
    }

    /// Attach a full `AddOverrideBuild` layer (overrides matching symbols in last-added order).
    pub fn add_override_build(
        &mut self,
        name: impl AsRef<str>,
        build: BuildArchive<'_>,
    ) -> Result<()> {
        let (build, _) = build.load(false)?;
        self.push_override(name.as_ref(), build);
        Ok(())
    }

    pub(crate) fn push_override(&mut self, name: &str, build: BuildData) {
        self.override_builds
            .push((name.to_ascii_lowercase(), build));
    }

    /// Attach a build strictly for explicit `SymbolOverride` lookups without overriding other base symbols.
    pub fn add_symbol_build(
        &mut self,
        name: impl AsRef<str>,
        build: BuildArchive<'_>,
    ) -> Result<()> {
        let (build, _) = build.load(false)?;
        self.insert_symbol_build(name.as_ref(), build);
        Ok(())
    }

    pub(crate) fn insert_symbol_build(&mut self, name: &str, build: BuildData) {
        self.symbol_builds.insert(name.to_ascii_lowercase(), build);
    }

    pub fn info(&self) -> AnimInfo {
        AnimInfo::from_parts(Some(&self.build), self.anim.as_ref())
    }

    fn resolve_named_build(&self, name: &str) -> Option<&BuildData> {
        let key = name.to_ascii_lowercase();
        if let Some(build) = self.symbol_builds.get(&key) {
            return Some(build);
        }
        if let Some((_, build)) = self.override_builds.iter().rev().find(|(k, _)| *k == key) {
            return Some(build);
        }
        if self.build.name.eq_ignore_ascii_case(&key)
            || self.base_build_key.as_deref() == Some(key.as_str())
        {
            return Some(&self.build);
        }
        None
    }

    fn resolve_element_source(
        &self,
        symbol_hash: u32,
        sym_overrides: &HashMap<u32, &SymbolOverride>,
    ) -> Option<(&BuildData, u32, Option<f32>)> {
        if let Some(ov) = sym_overrides.get(&symbol_hash) {
            let build = self.resolve_named_build(&ov.source_build)?;
            return Some((build, smallhash(&ov.source_symbol), ov.alpha));
        }
        if let Some((_, build)) = self
            .override_builds
            .iter()
            .rev()
            .find(|(_, build)| build.symbols.contains_key(&symbol_hash))
        {
            return Some((build, symbol_hash, None));
        }
        Some((&self.build, symbol_hash, None))
    }

    /// Encode one pose or the full clip, sharing one viewport across all its frames.
    pub fn render(&self, opts: &AnimRenderOptions) -> Result<Vec<u8>> {
        if let Frame::Index(_) = opts.frame {
            let bitmap = opts.format.into_still_bitmap()?;
            return encode_bitmap(&self.render_frame(opts)?, bitmap);
        }
        let renderer = Renderer::new(self, opts)?;
        let frames = &renderer.clip.frames;
        let viewport = renderer.viewport(frames)?;
        encode_animation(
            opts.format,
            viewport.layout.width,
            viewport.layout.height,
            renderer.clip.fps,
            frames.iter().map(|frame| renderer.draw(frame, &viewport)),
        )
    }

    /// Render one pose as RGBA pixels without encoding it.
    pub fn render_frame(&self, opts: &AnimRenderOptions) -> Result<RgbaImage> {
        let Frame::Index(index) = opts.frame else {
            return Err(Error::invalid_format("render_frame requires a frame index"));
        };
        let renderer = Renderer::new(self, opts)?;
        let clip = renderer.clip;
        let frame = clip.frames.get(index).ok_or_else(|| {
            Error::not_found(format!(
                "frame {index} in clip {:?} (available: 0..{})",
                clip.name,
                clip.frames.len()
            ))
        })?;
        renderer.draw(frame, &renderer.viewport(std::slice::from_ref(frame))?)
    }
}

struct Viewport {
    layout: Layout,
    left: f32,
    top: f32,
}

struct Renderer<'a> {
    set: &'a AnimSet,
    opts: &'a AnimRenderOptions,
    clip: &'a AnimClip,
    hide_layers: HashSet<u32>,
    hide_symbols: HashSet<u32>,
    overrides: HashMap<u32, &'a SymbolOverride>,
    colours: HashMap<u32, [f32; 4]>,
    tint: [f32; 4],
}

impl<'a> Renderer<'a> {
    fn new(set: &'a AnimSet, opts: &'a AnimRenderOptions) -> Result<Self> {
        validate_render_options(opts)?;
        let anim = set
            .anim
            .as_ref()
            .ok_or_else(|| Error::invalid_format("animation set has no anim.bin"))?;
        Ok(Self {
            set,
            opts,
            clip: select_clip(anim, opts)?,
            hide_layers: opts.hide_layers.iter().map(|s| smallhash(s)).collect(),
            hide_symbols: opts.hide_symbols.iter().map(|s| smallhash(s)).collect(),
            overrides: opts
                .symbol_overrides
                .iter()
                .map(|ov| (smallhash(&ov.target_symbol), ov))
                .collect(),
            colours: opts
                .symbol_colours
                .iter()
                .map(|(name, col)| (smallhash(name), sanitize_tint(*col)))
                .collect(),
            tint: opts.mult_colour.map(sanitize_tint).unwrap_or([1.0; 4]),
        })
    }

    fn triangles(&self, frame: &AnimFrame, mut visit: impl FnMut(DrawTri<'_>)) -> Result<()> {
        let mut count = 0;
        // Mirror shared side views around the clip origin, including element offsets.
        let scale_x = if self.opts.facing.mirrored(self.clip.facing_mask) {
            -self.opts.scale
        } else {
            self.opts.scale
        };
        // ANIM elements are stored front-to-back; draw in reverse painter's order.
        for el in frame.elements.iter().rev() {
            if self.hide_layers.contains(&el.folder_hash)
                || self.hide_symbols.contains(&el.symbol_hash)
            {
                continue;
            }
            let Some((src_build, lookup_hash, override_alpha)) = self
                .set
                .resolve_element_source(el.symbol_hash, &self.overrides)
            else {
                continue;
            };
            let Some(bframe) = src_build
                .symbols
                .get(&lookup_hash)
                .and_then(|frames| find_build_frame(frames, el.frame_num))
            else {
                continue;
            };
            let mut tint = self.tint;
            if let Some(sc) = self.colours.get(&el.symbol_hash) {
                for i in 0..4 {
                    tint[i] *= sc[i];
                }
            }
            if let Some(alpha) = override_alpha
                && alpha.is_finite()
            {
                tint[3] *= alpha.clamp(0.0, 1.0);
            }
            let slice = &src_build.vertices[bframe.vb_start..bframe.vb_start + bframe.num_verts];
            for tri in slice.as_chunks::<3>().0 {
                if count >= MAX_RENDER_TRIS {
                    return Err(Error::limit(
                        "rendered triangles",
                        MAX_RENDER_TRIS as u64,
                        (count + 1) as u64,
                    ));
                }
                let Some(atlas) = src_build.textures.get(tri[0].atlas_index) else {
                    continue;
                };
                let p = tri.map(|v| {
                    (
                        (el.m_a * v.x + el.m_c * v.y + el.m_tx) * scale_x,
                        (el.m_b * v.x + el.m_d * v.y + el.m_ty) * self.opts.scale,
                    )
                });
                if p.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
                    continue;
                }
                let uv = tri.map(|v| (v.u, v.v));
                count += 1;
                visit(DrawTri { atlas, p, uv, tint });
            }
        }
        Ok(())
    }

    fn viewport(&self, frames: &[AnimFrame]) -> Result<Viewport> {
        let (mut left, mut top) = (f32::INFINITY, f32::INFINITY);
        let (mut right, mut bottom) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for frame in frames {
            self.triangles(frame, |tri| {
                for (x, y) in tri.p {
                    left = left.min(x);
                    top = top.min(y);
                    right = right.max(x);
                    bottom = bottom.max(y);
                }
            })?;
        }
        if !left.is_finite() {
            // An empty pose has no bounds of its own.
            if frames.len() < self.clip.frames.len() {
                return self.viewport(&self.clip.frames);
            }
            return Err(Error::invalid_format(format!(
                "clip {:?} produced no drawable geometry",
                self.clip.name
            )));
        }
        let pad = self.opts.padding as f32;
        let size = |span: f32| {
            let n = (span.max(1.0) + 2.0 * pad).ceil();
            if n >= u32::MAX as f32 {
                return Err(Error::invalid_format("rendered bounds overflow"));
            }
            Ok(n as u32)
        };
        let layout = self
            .opts
            .canvas
            .layout(size(right - left)?, size(bottom - top)?)?;
        Ok(Viewport {
            layout,
            left: left - pad,
            top: top - pad,
        })
    }

    fn draw(&self, frame: &AnimFrame, view: &Viewport) -> Result<RgbaImage> {
        let Layout {
            width,
            height,
            scale,
            x,
            y,
        } = view.layout;
        let mut canvas = vec![0.0f32; width as usize * height as usize * 4];
        self.triangles(frame, |tri| {
            let p = tri.p.map(|(px, py)| {
                (
                    (px - view.left) * scale + x as f32,
                    (py - view.top) * scale + y as f32,
                )
            });
            rasterize_triangle(&mut canvas, width, height, tri.atlas, p, tri.uv, tri.tint);
        })?;
        let mut rgba = RgbaImage::new(width, height);
        for (src, dst) in canvas.iter().zip(rgba.iter_mut()) {
            *dst = (src.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        AlphaMode::from_backdrop(self.opts.backdrop).apply_premultiplied(&mut rgba);
        Ok(rgba)
    }
}

fn validate_render_options(opts: &AnimRenderOptions) -> Result<()> {
    if !opts.scale.is_finite() || opts.scale <= 0.0 || opts.scale > 64.0 {
        return Err(Error::invalid_format(format!(
            "render scale must be finite and in (0, 64] (got {})",
            opts.scale
        )));
    }
    if opts.padding > MAX_PADDING {
        return Err(Error::limit(
            "render padding",
            u64::from(MAX_PADDING),
            u64::from(opts.padding),
        ));
    }
    Ok(())
}

fn read_animation(bytes: &[u8]) -> Result<AnimData> {
    AnimZip::open(bytes)?
        .animation()?
        .ok_or_else(|| Error::not_found("anim.bin in animation ZIP"))
}

/// Inspect a build, animation, or both without loading any textures.
pub fn inspect_anim(build_zip: &[u8], anim_zip: Option<&[u8]>) -> Result<AnimInfo> {
    let mut zip = AnimZip::open(build_zip)?;
    let build = zip.build()?;
    let anim = match anim_zip {
        Some(bytes) => Some(read_animation(bytes)?),
        None => zip.animation()?,
    };
    if build.is_none() && anim.is_none() {
        return Err(Error::invalid_format(
            "ZIP contains neither build.bin nor anim.bin",
        ));
    }
    Ok(AnimInfo::from_parts(build.as_ref(), anim.as_ref()))
}

pub fn render_anim(
    build: BuildArchive<'_>,
    anim_zip: Option<&[u8]>,
    opts: &AnimRenderOptions,
) -> Result<Vec<u8>> {
    AnimSet::load(build, anim_zip)?.render(opts)
}

/// Render the first drawable frame of a single `build.bin` symbol (such as `SWAP_ICON`) at native scale.
pub(crate) fn render_symbol_frame(
    build: BuildData,
    symbol: &str,
    backdrop: Option<[u8; 3]>,
) -> Result<Option<RgbaImage>> {
    let symbol_hash = smallhash(symbol);
    let Some(frame_num) = build
        .symbols
        .get(&symbol_hash)
        .and_then(|frames| frames.iter().find(|frame| frame.num_verts >= 3))
        .map(|frame| frame.frame_num)
    else {
        return Ok(None);
    };
    let anim = AnimData {
        clips: vec![AnimClip {
            name: "icon".to_owned(),
            facing_mask: Facing::Any.bit(),
            root_hash: 0,
            fps: 30.0,
            frames: vec![AnimFrame {
                elements: vec![AnimElement {
                    symbol_hash,
                    frame_num,
                    folder_hash: 0,
                    m_a: 1.0,
                    m_b: 0.0,
                    m_c: 0.0,
                    m_d: 1.0,
                    m_tx: 0.0,
                    m_ty: 0.0,
                }],
            }],
        }],
        hash_names: HashMap::new(),
    };
    let set = AnimSet::from_parts(build, Some(anim));
    set.render_frame(&AnimRenderOptions {
        padding: 0,
        backdrop,
        ..AnimRenderOptions::default()
    })
    .map(Some)
}

fn sanitize_tint(raw: [f32; 4]) -> [f32; 4] {
    raw.map(|value| {
        if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            1.0
        }
    })
}

fn find_build_frame(frames: &[BuildFrame], req: u32) -> Option<&BuildFrame> {
    frames
        .iter()
        .find(|f| req >= f.frame_num && req < f.frame_num.saturating_add(f.duration.max(1)))
}

fn select_clip<'a>(anim: &'a AnimData, opts: &AnimRenderOptions) -> Result<&'a AnimClip> {
    if anim.clips.is_empty() {
        return Err(Error::invalid_format(
            "anim.bin contains no animation clips",
        ));
    }
    let bank = opts.bank.as_deref().map(smallhash);
    let preferred = ["scrapbook", "idle_loop", "idle", "anim"];
    let name = opts.clip.as_deref().or_else(|| {
        preferred
            .into_iter()
            .find(|name| anim.matching(bank, Some(name)).next().is_some())
    });
    let mut clips = anim.matching(bank, name);
    let first = clips.next().ok_or_else(|| match name {
        Some(name) => Error::not_found(format!("animation clip {name:?}")),
        None => Error::not_found("matching animation clip"),
    })?;
    Ok(std::iter::once(first)
        .chain(clips)
        .find(|clip| opts.facing.matches_mask(clip.facing_mask))
        .unwrap_or(first))
}

fn rasterize_triangle(
    canvas: &mut [f32],
    width: u32,
    height: u32,
    atlas: &RgbaImage,
    p: [(f32, f32); 3],
    uv: [(f32, f32); 3],
    tint: [f32; 4],
) {
    let area = edge(p[0], p[1], p[2]);
    if !area.is_finite() || area.abs() < 1e-6 {
        return;
    }
    // Keep mirrored/negative-determinant triangles drawable (no backface culling).
    let (v0, v1, v2, t0, t1, t2, area) = if area < 0.0 {
        (p[0], p[2], p[1], uv[0], uv[2], uv[1], -area)
    } else {
        (p[0], p[1], p[2], uv[0], uv[1], uv[2], area)
    };
    let inv_area = 1.0 / area;

    // Top-left fill rule prevents shared-diagonal double-blending seams on semi-transparent quads.
    let tl0 = is_top_left(v1, v2);
    let tl1 = is_top_left(v2, v0);
    let tl2 = is_top_left(v0, v1);

    let min_x = v0.0.min(v1.0).min(v2.0).floor().max(0.0) as u32;
    let max_x = v0.0.max(v1.0).max(v2.0).ceil().min((width - 1) as f32) as u32;
    let min_y = v0.1.min(v1.1).min(v2.1).floor().max(0.0) as u32;
    let max_y = v0.1.max(v1.1).max(v2.1).ceil().min((height - 1) as f32) as u32;

    for y in min_y..=max_y {
        let py = y as f32 + 0.5;
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let w0 = edge(v1, v2, (px, py));
            let w1 = edge(v2, v0, (px, py));
            let w2 = edge(v0, v1, (px, py));
            let inside0 = w0 > 0.0 || (w0 == 0.0 && tl0);
            let inside1 = w1 > 0.0 || (w1 == 0.0 && tl1);
            let inside2 = w2 > 0.0 || (w2 == 0.0 && tl2);
            if !(inside0 && inside1 && inside2) {
                continue;
            }
            let b0 = w0 * inv_area;
            let b1 = w1 * inv_area;
            let b2 = w2 * inv_area;
            let u = (b0 * t0.0 + b1 * t1.0 + b2 * t2.0).clamp(0.0, 1.0);
            let v = (b0 * t0.1 + b1 * t1.1 + b2 * t2.1).clamp(0.0, 1.0);
            let mut s = sample_bilinear_pma(atlas, u, v);
            // Apply tint in premultiplied space: RGB scaled by tint.rgb * tint.a, A by tint.a.
            s[0] *= tint[0] * tint[3];
            s[1] *= tint[1] * tint[3];
            s[2] *= tint[2] * tint[3];
            s[3] *= tint[3];
            if s[3] <= 0.0 {
                continue;
            }
            let dst_idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
            let inv_a = 1.0 - s[3].clamp(0.0, 1.0);
            canvas[dst_idx] = s[0] + canvas[dst_idx] * inv_a;
            canvas[dst_idx + 1] = s[1] + canvas[dst_idx + 1] * inv_a;
            canvas[dst_idx + 2] = s[2] + canvas[dst_idx + 2] * inv_a;
            canvas[dst_idx + 3] = s[3] + canvas[dst_idx + 3] * inv_a;
        }
    }
}

#[inline]
fn edge(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    (c.0 - a.0) * (b.1 - a.1) - (c.1 - a.1) * (b.0 - a.0)
}

#[inline]
fn is_top_left(a: (f32, f32), b: (f32, f32)) -> bool {
    let dy = b.1 - a.1;
    let dx = b.0 - a.0;
    dy > 0.0 || (dy == 0.0 && dx < 0.0)
}

fn sample_bilinear_pma(img: &RgbaImage, u: f32, v: f32) -> [f32; 4] {
    let w = img.width() as usize;
    let h = img.height() as usize;
    // BILD v=0 is bottom, v=1 is top (OpenGL UV origin), while decoded atlas is top-down.
    let fx = (u * w as f32 - 0.5).clamp(0.0, (w.saturating_sub(1)) as f32);
    let fy = ((1.0 - v) * h as f32 - 0.5).clamp(0.0, (h.saturating_sub(1)) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let dx = fx - x0 as f32;
    let dy = fy - y0 as f32;

    let p00 = fetch_px(img, w, x0, y0);
    let p10 = fetch_px(img, w, x1, y0);
    let p01 = fetch_px(img, w, x0, y1);
    let p11 = fetch_px(img, w, x1, y1);

    let mut out = [0.0f32; 4];
    for ch in 0..4 {
        let top = p00[ch] * (1.0 - dx) + p10[ch] * dx;
        let bot = p01[ch] * (1.0 - dx) + p11[ch] * dx;
        out[ch] = top * (1.0 - dy) + bot * dy;
    }
    out
}

#[inline]
fn fetch_px(rgba: &[u8], w: usize, x: usize, y: usize) -> [f32; 4] {
    let idx = (y * w + x) * 4;
    let alpha = rgba[idx + 3];
    std::array::from_fn(|ch| f32::from(rgba[idx + ch].min(alpha)) / 255.0)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::io::{Cursor, Write};
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    use super::{Facing, RgbaImage, smallhash};
    use crate::ktex::{KtexEncodeOptions, PixelFormat, encode_ktex};

    fn push_str(buf: &mut Vec<u8>, s: &str) {
        buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
    }

    fn push_quad(buf: &mut Vec<u8>, w: f32) {
        let quad = [
            (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, w),
            (16.0, 0.0, 0.0, 1.0, 0.0, w),
            (16.0, 16.0, 0.0, 1.0, 1.0, w),
            (0.0, 0.0, 0.0, 0.0, 0.0, w),
            (16.0, 16.0, 0.0, 1.0, 1.0, w),
            (0.0, 16.0, 0.0, 0.0, 1.0, w),
        ];
        for v in quad {
            for f in [v.0, v.1, v.2, v.3, v.4, v.5] {
                buf.extend_from_slice(&f.to_le_bytes());
            }
        }
    }

    pub(crate) fn make_build_bin(name: &str, symbols: &[&str]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"BILD");
        b.extend_from_slice(&6i32.to_le_bytes());
        b.extend_from_slice(&(symbols.len() as u32).to_le_bytes());
        b.extend_from_slice(&(symbols.len() as u32).to_le_bytes());
        push_str(&mut b, name);
        b.extend_from_slice(&1u32.to_le_bytes());
        push_str(&mut b, "atlas-0.tex");
        for (i, sym) in symbols.iter().enumerate() {
            b.extend_from_slice(&smallhash(sym).to_le_bytes());
            b.extend_from_slice(&1u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&1u32.to_le_bytes());
            for f in [0.0f32, 0.0, 16.0, 16.0] {
                b.extend_from_slice(&f.to_le_bytes());
            }
            b.extend_from_slice(&((i * 6) as u32).to_le_bytes());
            b.extend_from_slice(&6u32.to_le_bytes());
        }
        b.extend_from_slice(&((symbols.len() * 6) as u32).to_le_bytes());
        for _ in symbols {
            push_quad(&mut b, 0.0);
        }
        b.extend_from_slice(&(symbols.len() as u32).to_le_bytes());
        for sym in symbols {
            b.extend_from_slice(&smallhash(sym).to_le_bytes());
            push_str(&mut b, sym);
        }
        b
    }

    pub(crate) fn make_anim_bin(bank: &str, clip: &str, elements: &[(&str, f32)]) -> Vec<u8> {
        let mut a = Vec::new();
        a.extend_from_slice(b"ANIM");
        a.extend_from_slice(&4i32.to_le_bytes());
        a.extend_from_slice(&(elements.len() as u32).to_le_bytes());
        a.extend_from_slice(&1u32.to_le_bytes());
        a.extend_from_slice(&0u32.to_le_bytes());
        a.extend_from_slice(&1u32.to_le_bytes());
        push_str(&mut a, clip);
        a.push(Facing::Down.bit());
        a.extend_from_slice(&smallhash(bank).to_le_bytes());
        a.extend_from_slice(&30.0f32.to_le_bytes());
        a.extend_from_slice(&1u32.to_le_bytes());
        for f in [0.0f32, 0.0, 32.0, 16.0] {
            a.extend_from_slice(&f.to_le_bytes());
        }
        a.extend_from_slice(&0u32.to_le_bytes());
        a.extend_from_slice(&(elements.len() as u32).to_le_bytes());
        for &(sym, tx) in elements {
            a.extend_from_slice(&smallhash(sym).to_le_bytes());
            a.extend_from_slice(&0u32.to_le_bytes());
            a.extend_from_slice(&smallhash("layer").to_le_bytes());
            for f in [1.0f32, 0.0, 0.0, 1.0, tx, 0.0, 0.0] {
                a.extend_from_slice(&f.to_le_bytes());
            }
        }
        a.extend_from_slice(&1u32.to_le_bytes());
        a.extend_from_slice(&smallhash(bank).to_le_bytes());
        push_str(&mut a, bank);
        a
    }

    pub(crate) fn make_solid_tex(rgba: [u8; 4]) -> Vec<u8> {
        encode_ktex(
            RgbaImage::from_pixel(8, 8, image::Rgba(rgba)),
            &KtexEncodeOptions {
                format: PixelFormat::Rgba8,
                generate_mipmaps: false,
                premultiply_alpha: true,
                flip_y: true,
            },
        )
        .unwrap()
    }

    pub(crate) fn synthetic_parts(bank: &str) -> (Vec<u8>, Vec<u8>) {
        let mut build = Vec::new();
        build.extend_from_slice(b"BILD");
        build.extend_from_slice(&6i32.to_le_bytes());
        build.extend_from_slice(&2u32.to_le_bytes());
        build.extend_from_slice(&2u32.to_le_bytes());
        push_str(&mut build, "test_build");
        build.extend_from_slice(&2u32.to_le_bytes());
        push_str(&mut build, "atlas-0.tex");
        push_str(&mut build, "atlas-1.tex");

        build.extend_from_slice(&smallhash("body").to_le_bytes());
        build.extend_from_slice(&1u32.to_le_bytes());
        build.extend_from_slice(&0u32.to_le_bytes());
        build.extend_from_slice(&2u32.to_le_bytes());
        for f in [0.0f32, 0.0, 16.0, 16.0] {
            build.extend_from_slice(&f.to_le_bytes());
        }
        build.extend_from_slice(&0u32.to_le_bytes());
        build.extend_from_slice(&6u32.to_le_bytes());

        build.extend_from_slice(&smallhash("hat").to_le_bytes());
        build.extend_from_slice(&1u32.to_le_bytes());
        build.extend_from_slice(&0u32.to_le_bytes());
        build.extend_from_slice(&1u32.to_le_bytes());
        for f in [0.0f32, 0.0, 16.0, 16.0] {
            build.extend_from_slice(&f.to_le_bytes());
        }
        build.extend_from_slice(&6u32.to_le_bytes());
        build.extend_from_slice(&6u32.to_le_bytes());

        build.extend_from_slice(&12u32.to_le_bytes());
        let quad = |w: f32| {
            [
                (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, w),
                (16.0, 0.0, 0.0, 1.0, 0.0, w),
                (16.0, 16.0, 0.0, 1.0, 1.0, w),
                (0.0, 0.0, 0.0, 0.0, 0.0, w),
                (16.0, 16.0, 0.0, 1.0, 1.0, w),
                (0.0, 16.0, 0.0, 0.0, 1.0, w),
            ]
        };
        for v in quad(0.0).into_iter().chain(quad(1.0)) {
            for f in [v.0, v.1, v.2, v.3, v.4, v.5] {
                build.extend_from_slice(&f.to_le_bytes());
            }
        }
        build.extend_from_slice(&2u32.to_le_bytes());
        for s in ["body", "hat"] {
            build.extend_from_slice(&smallhash(s).to_le_bytes());
            push_str(&mut build, s);
        }

        let mut anim = Vec::new();
        anim.extend_from_slice(b"ANIM");
        anim.extend_from_slice(&4i32.to_le_bytes());
        anim.extend_from_slice(&2u32.to_le_bytes());
        anim.extend_from_slice(&1u32.to_le_bytes());
        anim.extend_from_slice(&0u32.to_le_bytes());
        anim.extend_from_slice(&1u32.to_le_bytes());
        push_str(&mut anim, "idle");
        anim.push(Facing::Down.bit());
        anim.extend_from_slice(&smallhash(bank).to_le_bytes());
        anim.extend_from_slice(&30.0f32.to_le_bytes());
        anim.extend_from_slice(&1u32.to_le_bytes());
        for f in [0.0f32, 0.0, 16.0, 16.0] {
            anim.extend_from_slice(&f.to_le_bytes());
        }
        anim.extend_from_slice(&0u32.to_le_bytes());
        anim.extend_from_slice(&2u32.to_le_bytes());
        anim.extend_from_slice(&smallhash("hat").to_le_bytes());
        anim.extend_from_slice(&0u32.to_le_bytes());
        anim.extend_from_slice(&smallhash("head").to_le_bytes());
        for f in [-1.0f32, 0.0, 0.0, 1.0, 16.0, 0.0, 0.0] {
            anim.extend_from_slice(&f.to_le_bytes());
        }
        anim.extend_from_slice(&smallhash("body").to_le_bytes());
        anim.extend_from_slice(&1u32.to_le_bytes());
        anim.extend_from_slice(&smallhash("torso").to_le_bytes());
        for f in [1.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
            anim.extend_from_slice(&f.to_le_bytes());
        }
        anim.extend_from_slice(&1u32.to_le_bytes());
        anim.extend_from_slice(&smallhash(bank).to_le_bytes());
        push_str(&mut anim, bank);

        (build, anim)
    }

    pub(crate) fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(name, bytes) in entries {
            writer.start_file(name, opt).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    pub(crate) fn make_synthetic_zip(bank: &str) -> Vec<u8> {
        let (build, anim) = synthetic_parts(bank);
        zip(&[
            ("build.bin", &build),
            ("anim.bin", &anim),
            ("atlas-0.tex", &make_solid_tex([255, 0, 0, 255])),
            ("atlas-1.tex", &make_solid_tex([0, 0, 255, 255])),
        ])
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{test_support::make_synthetic_zip, *};

    #[test]
    fn smallhash_matches_klei_sdbm() {
        assert_eq!(smallhash("swap_food"), smallhash("SWAP_FOOD"));
        assert_eq!(smallhash(""), 0);
        assert_eq!(smallhash("a"), u32::from(b'a'));
    }

    #[test]
    fn renders_dual_atlas_mirrored_and_validates_options() {
        let zip = make_synthetic_zip("test_bank");
        let empty = test_support::zip(&[]);
        assert!(matches!(
            inspect_anim(&empty, None),
            Err(Error::InvalidFormat(_))
        ));
        assert!(matches!(
            inspect_anim(&zip, Some(&empty)),
            Err(Error::NotFound(_))
        ));
        let info = inspect_anim(&zip, None).unwrap();
        assert_eq!(info.build_name.as_deref(), Some("test_build"));
        assert_eq!(info.clips.len(), 1);
        assert_eq!(info.clips[0].bank.as_deref(), Some("test_bank"));

        let set = AnimSet::load_with_textures(&zip, None, || {
            panic!("a self-contained build should not request external textures")
        })
        .unwrap();
        assert!(
            set.render_frame(&AnimRenderOptions {
                scale: 0.0,
                ..AnimRenderOptions::default()
            })
            .is_err()
        );
        assert!(
            set.render_frame(&AnimRenderOptions {
                canvas: Canvas::Fixed(0, 64),
                ..AnimRenderOptions::default()
            })
            .is_err()
        );

        let img = set
            .render_frame(&AnimRenderOptions {
                padding: 0,
                ..AnimRenderOptions::default()
            })
            .unwrap();
        assert_eq!(
            img.get_pixel(img.width() / 2, img.height() / 2).0,
            [0, 0, 255, 255]
        );

        let hidden = set
            .render_frame(&AnimRenderOptions {
                padding: 0,
                hide_layers: vec!["head".into()],
                ..AnimRenderOptions::default()
            })
            .unwrap();
        assert_eq!(
            hidden.get_pixel(hidden.width() / 2, hidden.height() / 2).0,
            [255, 0, 0, 255]
        );

        let hidden_sym = set
            .render_frame(&AnimRenderOptions {
                padding: 0,
                hide_symbols: vec!["hat".into()],
                ..AnimRenderOptions::default()
            })
            .unwrap();
        assert_eq!(
            hidden_sym
                .get_pixel(hidden_sym.width() / 2, hidden_sym.height() / 2)
                .0,
            [255, 0, 0, 255]
        );

        let swapped = set
            .render_frame(&AnimRenderOptions {
                padding: 0,
                symbol_overrides: vec![SymbolOverride {
                    target_symbol: "hat".into(),
                    source_build: "test_build".into(),
                    source_symbol: "body".into(),
                    alpha: Some(1.0),
                }],
                ..AnimRenderOptions::default()
            })
            .unwrap();
        assert_eq!(
            swapped
                .get_pixel(swapped.width() / 2, swapped.height() / 2)
                .0,
            [255, 0, 0, 255]
        );
    }

    #[test]
    fn animated_bitmaps_share_a_viewport_and_clear_empty_frames() {
        use image::{
            AnimationDecoder,
            codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder},
        };
        let zip = make_synthetic_zip("test_bank");
        let mut set = AnimSet::load(BuildArchive::zip(&zip), None).unwrap();
        let clip = &mut set.anim.as_mut().unwrap().clips[0];
        clip.facing_mask = Facing::Left.bit() | Facing::Right.bit();
        let frames = &mut clip.frames;
        let mut moved = frames[0].clone();
        for element in &mut moved.elements {
            element.m_tx += 20.0;
        }
        frames.push(AnimFrame { elements: vec![] });
        frames.push(moved);

        assert!(matches!(
            set.render(&AnimRenderOptions {
                format: RenderFormat::Gif,
                frame: Frame::Index(0),
                ..Default::default()
            }),
            Err(Error::InvalidFormat(_))
        ));

        for (format, facing) in [
            (RenderFormat::Png, Facing::Right),
            (RenderFormat::WebP, Facing::Left),
            (RenderFormat::Gif, Facing::Any),
        ] {
            let opts = AnimRenderOptions {
                format,
                facing,
                padding: 0,
                frame: Frame::All,
                ..Default::default()
            };
            let encoded = set.render(&opts).unwrap();
            assert!(crate::decode_bitmap(&encoded).is_err());
            let reader = Cursor::new(encoded);
            let frames = match format {
                RenderFormat::Png => PngDecoder::new(reader)
                    .unwrap()
                    .apng()
                    .unwrap()
                    .into_frames(),
                RenderFormat::WebP => WebPDecoder::new(reader).unwrap().into_frames(),
                RenderFormat::Gif => GifDecoder::new(reader).unwrap().into_frames(),
            }
            .collect_frames()
            .unwrap();
            assert_eq!(frames.len(), 3);
            let mut duration = 0.0;
            for (i, frame) in frames.iter().enumerate() {
                let (n, d) = frame.delay().numer_denom_ms();
                duration += f64::from(n) / f64::from(d);
                let expected = RgbaImage::from_fn(36, 16, |x, _| {
                    let x = if facing == Facing::Left { 35 - x } else { x };
                    if (i == 0 && x < 16) || (i == 2 && x >= 20) {
                        image::Rgba([0, 0, 255, 255])
                    } else {
                        image::Rgba([0; 4])
                    }
                });
                assert_eq!(frame.buffer(), &expected);
            }
            assert!((duration - 100.0).abs() < 0.01);
            let blank = set
                .render_frame(&AnimRenderOptions {
                    frame: Frame::Index(1),
                    ..opts.clone()
                })
                .unwrap();
            assert_eq!(frames[1].buffer(), &blank);
            if format != RenderFormat::Gif {
                let still = set
                    .render(&AnimRenderOptions {
                        frame: Frame::Index(2),
                        ..opts
                    })
                    .unwrap();
                assert_eq!(crate::decode_bitmap(&still).unwrap().dimensions(), (16, 16));
            }
        }
    }

    #[test]
    fn adjacent_triangles_share_one_edge_and_fill_from_the_top_left() {
        let atlas = RgbaImage::from_pixel(1, 1, image::Rgba([128; 4]));
        let mut canvas = [0.0; 3 * 3 * 4];
        let [a, b, c, d] = [(0.5, 0.5), (2.5, 0.5), (2.5, 2.5), (0.5, 2.5)];
        for corners in [[a, b, c], [a, c, d]] {
            rasterize_triangle(
                &mut canvas,
                3,
                3,
                &atlas,
                corners,
                [(0.5, 0.5); 3],
                [1.0; 4],
            );
        }
        let alpha: [u8; 9] = std::array::from_fn(|i| (canvas[i * 4 + 3] * 255.0).round() as u8);
        assert_eq!(alpha, [128, 128, 0, 128, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn samples_bild_v_axis_with_opengl_bottom_origin() {
        let img = RgbaImage::from_fn(8, 8, |_, y| {
            image::Rgba(if y < 4 {
                [0, 255, 0, 255]
            } else {
                [255, 255, 0, 255]
            })
        });
        let top = sample_bilinear_pma(&img, 0.5, 0.9);
        let bottom = sample_bilinear_pma(&img, 0.5, 0.1);
        assert!(top[0] < 0.05 && top[1] > 0.95);
        assert!(bottom[0] > 0.95 && bottom[1] > 0.95);
    }

    #[test]
    fn standalone_anim_set_loads_obfuscated_dyn_texture_packs() {
        let (build, anim) = test_support::synthetic_parts("dyn_bank");
        let build_zip = test_support::zip(&[("build.bin", &build)]);
        let anim_zip = test_support::zip(&[("anim.bin", &anim)]);
        let dyn_pack = encode_dyn(&test_support::zip(&[
            (
                "atlas-0.tex",
                &test_support::make_solid_tex([10, 200, 30, 255]),
            ),
            (
                "atlas-1.tex",
                &test_support::make_solid_tex([200, 10, 30, 255]),
            ),
        ]));
        let png = render_anim(
            BuildArchive::with_textures(&build_zip, &dyn_pack),
            Some(&anim_zip),
            &AnimRenderOptions {
                padding: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let img = crate::decode_bitmap(&png).unwrap();
        assert_eq!(img.get_pixel(8, 8).0, [200, 10, 30, 255]);
    }

    #[test]
    fn render_symbol_frame_returns_none_for_zero_vertex_frames() {
        let mut build = BuildArchive::zip(&make_synthetic_zip("bank"))
            .load(false)
            .unwrap()
            .0;
        build.symbols.insert(
            smallhash("SWAP_ICON"),
            vec![BuildFrame {
                frame_num: 0,
                duration: 1,
                vb_start: 0,
                num_verts: 0,
            }],
        );
        assert!(
            render_symbol_frame(build, "SWAP_ICON", None)
                .unwrap()
                .is_none()
        );
    }
}

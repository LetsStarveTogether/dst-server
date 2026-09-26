//! High-level entity, skin, icon, portrait, loading screen, and animation rendering.

use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap},
};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::{AssetEntry, AssetOrigin, AssetStore, BundlePool, ListFilter, optional};
use crate::{
    Canvas, Error, Frame, RenderFormat, Result, RgbaImage,
    anim::{
        AnimData, AnimRenderOptions, AnimSet, BuildData, Facing, SymbolOverride, load_build,
        render_symbol_frame, scan_anim_zip_clips, smallhash,
    },
    atlas::parse_atlas,
    decode_atlas_texture, encode_bitmap,
    io::{MAX_ENTRY_BYTES, read_bounded_file},
    ktex::{AlphaMode, KtexDecodeOptions},
    lua_meta::{ScrapbookEntry, Skin},
};

const HAT_LAYERS: &[&str] = &[
    "HAT",
    "HAIR_HAT",
    "HEAD_HAT",
    "HEAD_HAT_NOHELM",
    "HEAD_HAT_HELM",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderVariant {
    #[default]
    Auto,
    Portrait,
    Icon,
    Anim,
    Loading,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderOptions {
    pub variant: RenderVariant,
    pub format: RenderFormat,
    pub canvas: Canvas,
    /// Optional skin state (e.g. `"ghost_skin"`, `"werebeaver_skin"`). Requires `Auto` or `Anim`.
    pub state: Option<String>,
    /// Override the default clip in the entity's animation bank.
    pub clip: Option<String>,
    pub frame: Frame,
    pub backdrop: Option<[u8; 3]>,
}

impl RenderOptions {
    fn animation(&self, default_clip: Option<&str>) -> AnimRenderOptions {
        AnimRenderOptions {
            clip: self.clip.as_deref().or(default_clip).map(str::to_owned),
            frame: self.frame,
            format: self.format,
            canvas: self.canvas,
            backdrop: self.backdrop,
            ..AnimRenderOptions::default()
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct AnimBankIndex {
    by_bank_clip: HashMap<(u32, String), String>,
    by_bank: HashMap<u32, String>,
}

fn character_hide_layers(ghost: bool) -> Vec<String> {
    let mut layers = vec!["snow".into(), "mouseover".into()];
    if !ghost {
        layers.push("ARM_carry".into());
    }
    layers.extend(HAT_LAYERS.iter().copied().map(str::to_owned));
    layers
}

struct Mannequin {
    base_build: &'static str,
    bank: &'static str,
    hide_layers: Vec<String>,
    slot_swap: Option<(&'static str, &'static str)>,
}

fn mannequin_for(skin: &Skin) -> Option<Mannequin> {
    match skin.kind.as_str() {
        "body" | "hand" | "legs" | "feet" => Some(Mannequin {
            base_build: "wilson",
            bank: "wilson",
            hide_layers: character_hide_layers(false),
            slot_swap: None,
        }),
        "beard" => {
            let (base_build, source_symbol) = if skin.key.starts_with("webber_") {
                ("webber", "beardsilk_long")
            } else {
                ("wilson", "beard_long")
            };
            Some(Mannequin {
                base_build,
                bank: "wilson",
                hide_layers: character_hide_layers(false),
                slot_swap: Some(("beard", source_symbol)),
            })
        }
        "beef_body" | "beef_head" | "beef_horn" | "beef_feet" | "beef_tail" => Some(Mannequin {
            base_build: "beefalo_build",
            bank: "beefalo",
            hide_layers: vec!["snow".into(), "mouseover".into(), "HEAT".into()],
            slot_swap: None,
        }),
        _ => None,
    }
}

impl AssetStore {
    /// Render a portrait, icon, animation frame or loading screen as PNG.
    pub fn render(&self, key: &str) -> Result<Vec<u8>> {
        self.render_with(key, &RenderOptions::default())
    }

    /// Render a bitmap or, with `Frame::All`, the selected animation as APNG, WebP, or GIF.
    pub fn render_with(&self, key: &str, opts: &RenderOptions) -> Result<Vec<u8>> {
        if opts.frame != Frame::All {
            opts.format.into_still_bitmap()?;
        }
        let animate = opts.state.is_some() || opts.clip.is_some() || opts.frame != Frame::Index(0);
        if animate && !matches!(opts.variant, RenderVariant::Auto | RenderVariant::Anim) {
            return Err(Error::invalid_format(
                "skin states, clips, and frames other than index 0 require an animation",
            ));
        }
        let key = key.trim().to_ascii_lowercase();
        let decode_opts = KtexDecodeOptions {
            alpha: AlphaMode::from_backdrop(opts.backdrop),
            ..KtexDecodeOptions::default()
        };
        let variant = match opts.variant {
            RenderVariant::Auto if animate => RenderVariant::Anim,
            RenderVariant::Auto if key.starts_with("loading_") => RenderVariant::Loading,
            variant => variant,
        };
        let image = match variant {
            RenderVariant::Portrait => self.render_portrait(&key, &decode_opts)?,
            RenderVariant::Icon => self.render_icon(&key, &decode_opts)?,
            RenderVariant::Loading => self.render_loading(&key, &decode_opts)?,
            RenderVariant::Anim => return self.render_anim_entity(&key, opts),
            RenderVariant::Auto => {
                if let Some(entry) = self.cached_scrapbook()?.and_then(|s| s.get(&key)) {
                    match self.render_scrapbook_entry(entry, None, opts) {
                        Err(err @ (Error::NotFound(_) | Error::Unsupported(_))) => {
                            optional(self.render_icon(&key, &decode_opts))?.ok_or(err)?
                        }
                        result => return result,
                    }
                } else if let Some(image) = optional(self.render_portrait(&key, &decode_opts))? {
                    image
                } else if let Some(image) = optional(self.render_icon(&key, &decode_opts))? {
                    image
                } else {
                    return self.render_anim_entity(&key, opts);
                }
            }
        };
        encode_bitmap(
            &opts.canvas.place(image, opts.backdrop)?,
            opts.format.into_still_bitmap()?,
        )
    }

    fn is_character(&self, key: &str) -> Result<bool> {
        Ok(self
            .cached_characters()?
            .is_some_and(|chars| chars.iter().any(|c| c.eq_ignore_ascii_case(key))))
    }

    fn render_atlas_first(&self, xml_path: &str, opts: &KtexDecodeOptions) -> Result<RgbaImage> {
        let mut bundles = BundlePool::new();
        let atlas = parse_atlas(&self.read_text_with(&mut bundles, xml_path)?)?;
        let tex_path = self.atlas_texture_path(xml_path, &atlas.texture);
        let decoded = decode_atlas_texture(&self.read_with(&mut bundles, &tex_path)?, opts)?;
        match atlas.elements.first() {
            Some(first) => first.crop(&decoded),
            None => Ok(decoded),
        }
    }

    fn render_image(&self, stems: &[String], opts: &KtexDecodeOptions) -> Result<RgbaImage> {
        for stem in stems {
            let xml = format!("{stem}.xml");
            if self.contains(&xml) {
                return self.render_atlas_first(&xml, opts);
            }
        }
        for stem in stems {
            for ext in crate::atlas::TEXTURE_EXTENSIONS {
                let path = format!("{stem}.{ext}");
                if self.contains(&path) {
                    return decode_atlas_texture(&self.read(&path)?, opts);
                }
            }
        }
        Err(Error::not_found(format!(
            "{}.xml, .tex, .png or .webp",
            stems[0]
        )))
    }

    fn render_portrait(&self, key: &str, opts: &KtexDecodeOptions) -> Result<RgbaImage> {
        let direct = format!("bigportraits/{key}");
        let xml = format!("{direct}.xml");
        if self.contains(&xml) {
            return self.render_atlas_first(&xml, opts);
        }
        let stem = self
            .cached_skins()?
            .and_then(|skins| skins.get(key))
            .and_then(|skin| skin.portrait_path.as_deref())
            .and_then(|path| path.strip_suffix(".xml"))
            .map_or(direct, str::to_owned);
        self.render_image(&[stem, format!("bigportraits/{key}_none")], opts)
    }

    fn render_icon(&self, key: &str, opts: &KtexDecodeOptions) -> Result<RgbaImage> {
        let avatar = format!("avatar_{key}.tex");
        let (found, target, skin) = if self.is_character(key)? {
            (self.atlas_match(&avatar, false)?, avatar.as_str(), None)
        } else {
            let entry = self.cached_scrapbook()?.and_then(|s| s.get(key));
            let skins = if entry.is_none() {
                self.cached_skins()?
            } else {
                None
            };
            let skin = skins.and_then(|map| map.get(key));
            // Non-item skins (character bases, clothing, beards, beefalo) use `SWAP_ICON` rather than XML atlases.
            if let Some(skin) = skin
                && skin.kind != "item"
            {
                return self.render_swap_icon(&skin.build, opts);
            }
            let (target, mut candidate) = if let (Some(map), Some(skin)) = (skins, skin) {
                self.skin_icon(map, skin, skin.icon_name().unwrap_or(key))?
            } else {
                let target = entry.and_then(|e| e.tex.as_deref()).unwrap_or(key);
                let inventory =
                    matches!(entry.and_then(|e| e.kind.as_deref()), Some("item" | "food"));
                (target, self.atlas_match(target, inventory)?)
            };
            // An images-only source has avatars without constants.lua; preserve any existing match if avatar is absent.
            if entry.is_none() && candidate.is_none_or(|m| !self.contains(&m.tex_path)) {
                candidate = self.atlas_match(&avatar, false)?.or(candidate);
            }
            (candidate, target, skin)
        };
        if let Some(found) = found {
            let decoded = decode_atlas_texture(&self.read(&found.tex_path)?, opts)?;
            return found.element.crop(&decoded);
        }
        let stem = format!("images/{}", crate::atlas::sprite_stem(target));
        // A sheet name alone does not identify an icon within the atlas.
        if !self.contains(&format!("{stem}.xml"))
            && let Some(image) = optional(self.render_image(&[stem], opts))?
        {
            return Ok(image);
        }
        if let Some(skin) = skin {
            return self.render_swap_icon(&skin.build, opts);
        }
        Err(Error::not_found(format!("icon {key:?}")))
    }

    fn render_swap_icon(&self, build_name: &str, opts: &KtexDecodeOptions) -> Result<RgbaImage> {
        let mut bundles = BundlePool::new();
        let (build, _) = self.read_build(&mut bundles, build_name, false)?;
        let backdrop = match opts.alpha {
            AlphaMode::CompositeBackdrop(rgb) => Some(rgb),
            _ => None,
        };
        render_symbol_frame(build, "SWAP_ICON", backdrop)?
            .ok_or_else(|| Error::not_found(format!("SWAP_ICON in {build_name}")))
    }

    fn render_loading(&self, key: &str, opts: &KtexDecodeOptions) -> Result<RgbaImage> {
        self.render_image(&[format!("images/bg_loading_{key}")], opts)
    }

    fn render_anim_entity(&self, key: &str, opts: &RenderOptions) -> Result<Vec<u8>> {
        if opts.state.is_none()
            && let Some(entry) = self.cached_scrapbook()?.and_then(|s| s.get(key))
        {
            return self.render_scrapbook_entry(entry, None, opts);
        }
        if let Some(skin) = self
            .cached_skins()?
            .and_then(|s| s.get(key).or_else(|| s.get(&format!("{key}_none"))))
        {
            return self.render_skin_build(skin, opts);
        }
        if opts.state.is_some() {
            return Err(Error::not_found(format!("skin {key}")));
        }
        let state = self.is_character(key)?.then_some("normal_skin");
        self.render_build(key, state, opts)
    }

    fn render_skin_build(&self, skin: &Skin, opts: &RenderOptions) -> Result<Vec<u8>> {
        let state = opts
            .state
            .as_deref()
            .unwrap_or("normal_skin")
            .trim()
            .to_ascii_lowercase();
        let build = if state == "normal_skin" {
            &skin.build
        } else {
            skin.states
                .get(&state)
                .ok_or_else(|| Error::not_found(format!("skin {} state {state}", skin.key)))?
        };
        if skin.kind == "item"
            && let Some(base) = &skin.base_prefab
            && let Some(scrapbook) = self.cached_scrapbook()?
            && let Some(item) = scrapbook.get(base).or_else(|| {
                base.strip_suffix("_item")
                    .or_else(|| base.strip_suffix("_waxed"))
                    .and_then(|stem| scrapbook.get(stem))
            })
        {
            return self.render_scrapbook_entry(item, Some(build), opts);
        }
        if let Some(mannequin) = mannequin_for(skin) {
            return self.render_mannequin_skin(mannequin, skin, build, opts);
        }
        let build_state = (skin.kind == "base").then_some(state.as_str());
        self.render_build(build, build_state, opts)
    }

    fn render_mannequin_skin(
        &self,
        mannequin: Mannequin,
        skin: &Skin,
        build: &str,
        opts: &RenderOptions,
    ) -> Result<Vec<u8>> {
        let mut bundles = BundlePool::new();
        let anim = opts.animation(Some("idle_loop"));
        let mut set = self.animation_set(
            &mut bundles,
            mannequin.base_build,
            Some(mannequin.bank),
            anim.clip.as_deref(),
        )?;
        let (skin_data, _) = self.read_build(&mut bundles, build, false)?;
        let mut symbol_overrides = Vec::new();
        if let Some((target, source)) = mannequin.slot_swap {
            if skin_data.has_symbol(source) {
                set.insert_symbol_build(build, skin_data);
                symbol_overrides.push(SymbolOverride {
                    target_symbol: target.to_owned(),
                    source_build: build.to_owned(),
                    source_symbol: source.to_owned(),
                    alpha: None,
                });
            }
        } else {
            for (target, source) in &skin.default_symbol_overrides {
                symbol_overrides.push(SymbolOverride {
                    target_symbol: target.clone(),
                    source_build: build.to_owned(),
                    source_symbol: source.clone(),
                    alpha: None,
                });
            }
            set.push_override(build, skin_data);
        }
        set.render(&AnimRenderOptions {
            bank: Some(mannequin.bank.to_owned()),
            hide_layers: mannequin.hide_layers,
            hide_symbols: skin.symbol_hides.clone(),
            symbol_overrides,
            ..anim
        })
    }

    fn render_build(
        &self,
        key: &str,
        state: Option<&str>,
        opts: &RenderOptions,
    ) -> Result<Vec<u8>> {
        let mut hide_layers = vec!["snow".into(), "mouseover".into()];
        // GetSkinModes in skinsutils.lua selects a distinct bank for ghosts and Woodie's forms.
        let (bank, default_clip) = if let Some(state) = state
            && state.starts_with("ghost_")
        {
            hide_layers = character_hide_layers(true);
            ("ghost", Some("idle"))
        } else if let Some(form @ ("werebeaver_skin" | "weregoose_skin" | "weremoose_skin")) = state
        {
            (
                form.strip_suffix("_skin").unwrap_or(form),
                Some("idle_loop"),
            )
        } else if state.is_some() {
            // Match unequipped character visibility in player_common_extensions.lua & skinspuppet.lua.
            hide_layers = character_hide_layers(false);
            ("wilson", Some("idle_loop"))
        } else {
            (key, None)
        };
        let mut bundles = BundlePool::new();
        let anim = opts.animation(default_clip);
        let lookup_bank = (state.is_some() || opts.clip.is_some()).then_some(bank);
        let set = self.animation_set(&mut bundles, key, lookup_bank, anim.clip.as_deref())?;
        set.render(&AnimRenderOptions {
            bank: (state.is_some() || set.has_clip(Some(bank), None)).then(|| bank.to_owned()),
            hide_layers,
            ..anim
        })
    }

    fn read_build<'a>(
        &'a self,
        bundles: &mut BundlePool<'a>,
        name: &str,
        include_animation: bool,
    ) -> Result<(BuildData, Option<AnimData>)> {
        let entry = self
            .find_anim_zip(name)
            .ok_or_else(|| Error::not_found(format!("build archive anim/{name}.zip")))?;
        let bytes = entry.read(bundles)?;
        load_build(&bytes, include_animation, || {
            let path = entry.logical_path.to_ascii_lowercase();
            let Some(stem) = path
                .strip_suffix(".zip")
                .filter(|s| s.starts_with("anim/dynamic/"))
            else {
                return Ok(None);
            };
            self.read_with(bundles, &format!("{stem}.dyn"))
                .map(|raw| Some(Cow::Owned(raw)))
        })
    }

    fn animation_set<'a>(
        &'a self,
        bundles: &mut BundlePool<'a>,
        build: &str,
        required_bank: Option<&str>,
        clip: Option<&str>,
    ) -> Result<AnimSet> {
        // Check the build before searching all animation banks.
        let (base, anim) = self.read_build(bundles, build, true)?;
        let mut set = AnimSet::from_parts(base, anim);
        let bank = required_bank.unwrap_or(build);
        if !set.has_clip(required_bank, clip)
            && let Some(bytes) = self.resolve_anim_bytes(bundles, build, bank, clip)?
        {
            set.load_animation(&bytes)?;
        }
        if !set.has_anim() {
            return Err(Error::not_found(format!("animation bank {bank:?}")));
        }
        set.set_base_build_key(build);
        Ok(set)
    }

    fn render_scrapbook_entry(
        &self,
        entry: &ScrapbookEntry,
        skin_build: Option<&str>,
        opts: &RenderOptions,
    ) -> Result<Vec<u8>> {
        let base = entry.build.as_deref().unwrap_or(&entry.prefab);
        let mut bank_name = entry.bank.as_deref().unwrap_or(base);
        let anim = opts.animation(entry.anim.as_deref());
        let mut bundles = BundlePool::new();
        // Keep `base` as the underlying build so partial item skins fall back like DST `SetSkin`.
        let mut set =
            self.animation_set(&mut bundles, base, Some(bank_name), anim.clip.as_deref())?;

        let mut loaded = BTreeSet::from([base.to_ascii_lowercase()]);
        for name in &entry.override_builds {
            if loaded.insert(name.to_ascii_lowercase()) {
                let (build, _) = self.read_build(&mut bundles, name, false)?;
                set.push_override(name, build);
            }
        }

        let mut symbol_overrides = entry.symbol_overrides.clone();
        if let Some(skin) = skin_build
            && !skin.eq_ignore_ascii_case(base)
        {
            let (skin_data, skin_anim) = self.read_build(&mut bundles, skin, true)?;
            if let Some(skin_anim) = skin_anim
                && skin_anim.has_clip(Some(skin), anim.clip.as_deref())
            {
                set.set_animation(skin_anim);
                bank_name = skin;
            }
            for ov in &mut symbol_overrides {
                if skin_data.has_symbol(&ov.source_symbol) {
                    ov.source_build = skin.to_owned();
                }
            }
            loaded.insert(skin.to_ascii_lowercase());
            set.push_override(skin, skin_data);
        }

        for symbol in &symbol_overrides {
            let name = &symbol.source_build;
            if loaded.insert(name.to_ascii_lowercase()) {
                let (build, _) = self.read_build(&mut bundles, name, false)?;
                set.insert_symbol_build(name, build);
            }
        }

        let mut hide_layers = vec!["snow".to_string(), "mouseover".to_string()];
        hide_layers.extend(entry.hide_layers.iter().cloned());

        set.render(&AnimRenderOptions {
            bank: (entry.bank.is_some() || set.has_clip(Some(bank_name), None))
                .then(|| bank_name.to_owned()),
            facing: entry
                .facing
                .and_then(Facing::from_dst_id)
                .unwrap_or(Facing::Down),
            scale: entry
                .scale
                .filter(|s| s.is_finite() && *s > 0.0)
                .unwrap_or(1.0)
                .clamp(0.1, 4.0),
            hide_layers,
            hide_symbols: entry.hide_symbols.clone(),
            symbol_overrides,
            mult_colour: entry.mult_colour,
            symbol_colours: entry.symbol_colours.clone(),
            ..anim
        })
    }

    fn find_anim_zip(&self, name: &str) -> Option<&AssetEntry> {
        // Prefer live dynamic builds over legacy `anim/` copies when their `.dyn` pack is present.
        let dynamic_zip = format!("anim/dynamic/{name}.zip");
        if self.contains(&format!("anim/dynamic/{name}.dyn"))
            && let Some(entry) = self.entry(&dynamic_zip)
        {
            return Some(entry);
        }
        self.entry(&format!("anim/{name}.zip"))
            .or_else(|| self.entry(&dynamic_zip))
    }

    /// Resolve an `anim.bin`-bearing archive for `(bank, clip)`, trying fast paths first and
    /// falling back to a lazily cached parallel index over `anim/*.zip`.
    fn resolve_anim_bytes<'a>(
        &'a self,
        bundles: &mut BundlePool<'a>,
        build_name: &str,
        bank: &str,
        clip: Option<&str>,
    ) -> Result<Option<Vec<u8>>> {
        let bank_hash = smallhash(bank);
        let clip = clip.map(str::to_ascii_lowercase);
        // Many official builds share actions in a separate archive.
        let shared = match bank {
            "wilson" => "player_idles".to_string(),
            "ghost" => "player_ghost_withhat".to_string(),
            _ => format!("{bank}_basic"),
        };
        for candidate in [bank, &shared] {
            if !candidate.eq_ignore_ascii_case(build_name)
                && let Some(entry) = self.find_anim_zip(candidate)
            {
                let raw = entry.read(bundles)?;
                if scan_anim_zip_clips(&raw)?.iter().any(|(hash, name)| {
                    *hash == bank_hash && clip.as_ref().is_none_or(|c| c == name)
                }) {
                    return Ok(Some(raw));
                }
            }
        }

        let index = self.anim_bank_index();
        let target = match clip {
            Some(name) => index.by_bank_clip.get(&(bank_hash, name)),
            None => index.by_bank.get(&bank_hash),
        };
        target.map(|path| self.read_with(bundles, path)).transpose()
    }

    fn anim_bank_index(&self) -> &AnimBankIndex {
        self.caches.anim_bank.get_or_init(|| {
            let filter = ListFilter {
                prefix: Some("anim/".into()),
                extension: Some("zip".into()),
                ..ListFilter::default()
            };
            let anim_zips: Vec<&AssetEntry> = self
                .matching(&filter)
                .filter(|e| {
                    !e.logical_path
                        .to_ascii_lowercase()
                        .starts_with("anim/dynamic/")
                })
                .collect();

            let mut results: Vec<(String, Vec<(u32, String)>)> = anim_zips
                .par_iter()
                .filter_map(|e| match &e.origin {
                    AssetOrigin::Loose { path } => {
                        let raw = read_bounded_file(path, MAX_ENTRY_BYTES).ok()?;
                        let clips = scan_anim_zip_clips(&raw).ok()?;
                        (!clips.is_empty()).then_some((e.logical_path.clone(), clips))
                    }
                    AssetOrigin::Bundle { .. } => None,
                })
                .collect();

            let mut bundles = BundlePool::new();
            for entry in anim_zips {
                if matches!(entry.origin, AssetOrigin::Bundle { .. })
                    && let Ok(raw) = entry.read(&mut bundles)
                    && let Ok(clips) = scan_anim_zip_clips(&raw)
                    && !clips.is_empty()
                {
                    results.push((entry.logical_path.clone(), clips));
                }
            }

            results.sort_by(|a, b| a.0.cmp(&b.0));

            let mut by_bank_clip = HashMap::new();
            let mut by_bank = HashMap::new();
            for (path, clips) in results {
                let lower = path.to_ascii_lowercase();
                let is_basic = lower.contains("_basic.zip") || lower.contains("_idles.zip");
                for (bh, clip_lower) in clips {
                    by_bank_clip
                        .entry((bh, clip_lower))
                        .or_insert_with(|| path.clone());
                    if is_basic || !by_bank.contains_key(&bh) {
                        by_bank.insert(bh, path.clone());
                    }
                }
            }
            AnimBankIndex {
                by_bank_clip,
                by_bank,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Cursor};

    use image::{
        ImageDecoder, Rgba,
        codecs::{png::PngDecoder, webp::WebPDecoder},
    };

    use super::*;
    use crate::{
        BitmapFormat, KtexEncodeOptions, PixelFormat, anim::test_support::make_synthetic_zip,
        decode_bitmap, ktex::encode_ktex,
    };

    #[test]
    fn static_images_share_canvas_backdrop_and_output_format() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        for dir in ["scripts/prefabs", "images", "bigportraits"] {
            fs::create_dir_all(data.join(dir))?;
        }
        let mut pixels = RgbaImage::new(2, 1);
        pixels.put_pixel(1, 0, Rgba([10, 20, 30, 255]));
        let webp = encode_bitmap(&pixels, BitmapFormat::WebP)?;
        let png = encode_bitmap(&pixels, BitmapFormat::Png)?;
        let tex = encode_ktex(
            pixels.clone(),
            &KtexEncodeOptions {
                format: PixelFormat::Rgba8,
                ..KtexEncodeOptions::default()
            },
        )?;
        fs::write(data.join("bigportraits/hero.webp"), &webp)?;
        fs::write(data.join("images/bg_loading_loading_sky.png"), png)?;
        fs::write(data.join("images/stone.tex"), tex)?;
        fs::write(data.join("images/sheet.webp"), webp)?;
        fs::write(
            data.join("scripts/prefabs/skinprefabs.lua"),
            r#"CreatePrefabSkin("gem_pet", {type="item", granted_items={"gem"}})
               CreatePrefabSkin("gem", {type="item", build_name_override="gem_pet"})"#,
        )?;
        fs::write(
            data.join("images/missing.xml"),
            r#"<Atlas><Texture filename="missing.tex"/><Elements><Element name="gem_pet.tex" u1="0" u2="1" v1="0" v2="1"/></Elements></Atlas>"#,
        )?;
        fs::write(
            data.join("images/sheet.xml"),
            r#"<Atlas><Texture filename="sheet.webp"/><Elements><Element name="gem.tex" u1="0.5" u2="1" v1="0" v2="1"/></Elements></Atlas>"#,
        )?;
        let store = AssetStore::open(root.path())?;
        let opts = RenderOptions {
            format: RenderFormat::WebP,
            canvas: Canvas::Fixed(4, 3),
            backdrop: Some([1, 2, 3]),
            ..RenderOptions::default()
        };
        for key in ["hero", "loading_sky", "stone"] {
            assert_eq!(decode_bitmap(&store.render(key)?)?, pixels);
            let output = store.render_with(key, &opts)?;
            assert_eq!(
                image::guess_format(&output).unwrap(),
                image::ImageFormat::WebP
            );
            let image = decode_bitmap(&output)?;
            assert_eq!(image.dimensions(), (4, 3));
            assert_eq!(image.get_pixel(0, 0).0, [1, 2, 3, 255]);
            assert_eq!(image.get_pixel(1, 1).0, [1, 2, 3, 255]);
            assert_eq!(image.get_pixel(2, 1).0, [10, 20, 30, 255]);
        }
        let gem = decode_bitmap(&store.render("gem")?)?;
        let pet = store.search("gem_pet", Some(crate::CatalogKind::Skin), 1)?;
        assert_eq!(pet[0].icon_tex.as_deref(), Some("gem.tex"));
        assert_eq!(
            store.render_icon("gem_pet", &KtexDecodeOptions::default())?,
            gem
        );
        assert_eq!(gem.dimensions(), (1, 1));
        assert_eq!(gem.get_pixel(0, 0).0, [10, 20, 30, 255]);
        assert!(matches!(store.render("sheet"), Err(Error::NotFound(_))));

        for (variant, key, frame, clip) in [
            (RenderVariant::Portrait, "hero", Frame::All, None),
            (RenderVariant::Loading, "loading_sky", Frame::Index(1), None),
            (
                RenderVariant::Icon,
                "stone",
                Frame::Index(0),
                Some("idle".into()),
            ),
        ] {
            let mut request = RenderOptions {
                variant,
                frame,
                clip,
                ..RenderOptions::default()
            };
            assert!(matches!(
                store.render_with(key, &request),
                Err(Error::InvalidFormat(_))
            ));
            request.variant = RenderVariant::Auto;
            assert!(matches!(
                store.render_with(key, &request),
                Err(Error::NotFound(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn clip_override_uses_the_scrapbook_bank_and_display_rules() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        for dir in ["scripts/screens/redux", "anim", "images"] {
            fs::create_dir_all(data.join(dir))?;
        }
        fs::write(
            data.join("scripts/screens/redux/scrapbookdata.lua"),
            r#"return {
                doll = { build="outfit", bank="puppet", anim="absent", scale=2, hide="head" },
                lost = { build="outfit", bank="missing" }
            }"#,
        )?;
        fs::write(data.join("anim/outfit.zip"), make_synthetic_zip("other"))?;
        fs::write(data.join("anim/actions.zip"), make_synthetic_zip("puppet"))?;
        let icon = RgbaImage::new(1, 1);
        fs::write(
            data.join("images/doll.png"),
            encode_bitmap(&icon, BitmapFormat::Png)?,
        )?;
        let store = AssetStore::open(root.path())?;
        assert_eq!(decode_bitmap(&store.render("doll")?)?, icon);
        let mut opts = RenderOptions {
            clip: Some("IDLE".into()),
            format: RenderFormat::WebP,
            backdrop: Some([1, 2, 3]),
            ..RenderOptions::default()
        };
        let pose = decode_bitmap(&store.render_with("doll", &opts)?)?;
        assert_eq!(pose.dimensions(), (64, 64));
        assert_eq!(pose.get_pixel(0, 0).0, [1, 2, 3, 255]);
        assert_eq!(pose.get_pixel(32, 32).0, [255, 0, 0, 255]);
        assert!(matches!(
            store.render_with("lost", &opts),
            Err(Error::NotFound(_))
        ));

        opts.frame = Frame::All;
        opts.canvas = Canvas::Fixed(80, 72);
        let animation = store.render_with("doll", &opts)?;
        let webp = WebPDecoder::new(Cursor::new(animation)).unwrap();
        assert!(webp.has_animation());
        assert_eq!(webp.dimensions(), (80, 72));
        opts.format = RenderFormat::Gif;
        let gif = store.render_with("doll", &opts)?;
        assert!(gif.starts_with(b"GIF89a"));
        assert!(gif.windows(11).any(|w| w == b"NETSCAPE2.0"));
        opts.frame = Frame::Index(0);
        assert!(matches!(
            store.render_with("doll", &opts),
            Err(Error::InvalidFormat(_))
        ));
        opts.format = RenderFormat::WebP;
        opts.frame = Frame::Index(1);
        assert!(matches!(
            store.render_with("doll", &opts),
            Err(Error::NotFound(_))
        ));
        opts.frame = Frame::Index(0);
        opts.clip = Some("missing".into());
        assert!(matches!(
            store.render_with("doll", &opts),
            Err(Error::NotFound(_))
        ));
        Ok(())
    }

    #[test]
    fn dynamic_textures_fill_missing_atlases_for_all_build_roles() -> Result<()> {
        use crate::anim::{
            encode_dyn,
            test_support::{make_solid_tex, synthetic_parts, zip},
        };

        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let dynamic = data.join("anim/dynamic");
        fs::create_dir_all(&dynamic)?;
        fs::create_dir_all(data.join("scripts/screens/redux"))?;
        fs::write(
            data.join("scripts/screens/redux/scrapbookdata.lua"),
            r#"return {
                layered = { build="base", overridebuild="outfit" },
                swapped = { build="base", overridesymbol={"hat","outfit","body"} }
            }"#,
        )?;
        fs::write(data.join("anim/base.zip"), make_synthetic_zip("base"))?;
        let (build, anim) = synthetic_parts("outfit");
        let green = [0, 255, 0, 255];
        let yellow = [255, 255, 0, 255];
        let outfit = zip(&[
            ("build.bin", &build),
            ("anim.bin", &anim),
            ("atlas-0.tex", &make_solid_tex(green)),
        ]);
        fs::write(dynamic.join("outfit.zip"), &outfit)?;
        let textures = dynamic.join("outfit.dyn");
        let plain_dyn = zip(&[
            ("sub/ATLAS-1.TEX", &make_solid_tex(yellow)),
            ("atlas-0.tex", b"unused"),
        ]);
        for dyn_bytes in [plain_dyn.clone(), encode_dyn(&plain_dyn)] {
            fs::write(&textures, &dyn_bytes)?;
            let store = AssetStore::open(root.path())?;
            for (key, expected) in [
                ("outfit", yellow),
                ("dynamic/outfit", yellow),
                ("layered", yellow),
                ("swapped", green),
            ] {
                let image = decode_bitmap(&store.render(key)?)?;
                assert_eq!(image.get_pixel(24, 24).0, expected, "{key}");
            }
        }

        fs::write(&textures, zip(&[("atlas-1.tex", b"damaged")]))?;
        assert!(matches!(
            store_render(root.path(), "outfit"),
            Err(Error::InvalidFormat(_))
        ));
        fs::write(&textures, b"unknown")?;
        assert!(matches!(
            store_render(root.path(), "outfit"),
            Err(Error::InvalidFormat(_))
        ));
        for bad_entry in ["anim.bin", "atlas-0.tex"] {
            fs::write(
                dynamic.join("outfit.zip"),
                zip(&[("build.bin", &build), (bad_entry, b"damaged")]),
            )?;
            assert!(matches!(
                store_render(root.path(), "outfit"),
                Err(Error::InvalidFormat(_))
            ));
        }
        // Live `anim/dynamic/outfit.zip` + `.dyn` takes precedence over a legacy `anim/outfit.zip`.
        fs::write(dynamic.join("outfit.zip"), &outfit)?;
        fs::write(&textures, encode_dyn(&plain_dyn))?;
        fs::write(data.join("anim/outfit.zip"), &outfit)?;
        assert_eq!(
            decode_bitmap(&store_render(root.path(), "outfit")?)?
                .get_pixel(24, 24)
                .0,
            yellow
        );
        // Without `anim/dynamic/outfit.zip`, `anim/outfit.zip` does not pull from `anim/dynamic/outfit.dyn`.
        fs::remove_file(dynamic.join("outfit.zip"))?;
        assert!(matches!(
            store_render(root.path(), "outfit"),
            Err(Error::NotFound(_))
        ));
        Ok(())
    }

    fn store_render(root: &std::path::Path, key: &str) -> Result<Vec<u8>> {
        AssetStore::open(root)?.render(key)
    }

    #[test]
    fn renders_selected_skin_state_standalone_bank_and_propagates_corrupt_errors() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        for dir in [
            "scripts/prefabs",
            "scripts/screens/redux",
            "anim/dynamic",
            "bigportraits",
        ] {
            fs::create_dir_all(data.join(dir))?;
        }
        fs::write(
            data.join("scripts/prefabs/skinprefabs.lua"),
            r#"CreatePrefabSkin("hero_red", { type="base", skins={ normal_skin="hero_red", ghost_skin="spirit" } })"#,
        )?;
        fs::write(
            data.join("anim/dynamic/spirit.zip"),
            make_synthetic_zip("other_bank"),
        )?;
        fs::write(
            data.join("anim/player_ghost_withhat.zip"),
            make_synthetic_zip("ghost"),
        )?;
        // Standalone archive whose filename stem differs from its internal bank name.
        fs::write(
            data.join("anim/custom_build.zip"),
            make_synthetic_zip("custom_internal_bank"),
        )?;
        fs::write(
            data.join("scripts/screens/redux/scrapbookdata.lua"),
            r#"return { doll = { prefab="doll", build="custom_build", bank="custom_internal_bank", overridebuild="damaged" } }"#,
        )?;
        fs::write(data.join("anim/damaged.zip"), b"NOT_ZIP")?;
        // Corrupt portrait file should fail with InvalidFormat even in Auto mode.
        fs::write(data.join("bigportraits/broken.tex"), b"NOT_KTEX")?;

        let store = AssetStore::open(root.path())?;
        let mut opts = RenderOptions {
            state: Some(" GHOST_SKIN ".into()),
            ..RenderOptions::default()
        };
        assert!(
            store
                .render_with("hero_red", &opts)?
                .starts_with(b"\x89PNG")
        );
        opts.frame = Frame::All;
        let png = store.render_with("hero_red", &opts)?;
        assert!(
            PngDecoder::new(Cursor::new(png))
                .unwrap()
                .is_apng()
                .unwrap()
        );
        opts.frame = Frame::Index(0);
        opts.variant = RenderVariant::Portrait;
        assert!(matches!(
            store.render_with("hero_red", &opts),
            Err(Error::InvalidFormat(_))
        ));
        opts.variant = RenderVariant::Auto;
        opts.state = Some("normal_skin".into());
        assert!(matches!(
            store.render_with("hero_red", &opts),
            Err(Error::NotFound(_))
        ));

        assert!(store.render("custom_build")?.starts_with(b"\x89PNG"));
        assert!(matches!(store.render("doll"), Err(Error::InvalidFormat(_))));
        assert!(matches!(
            store.render("broken"),
            Err(Error::InvalidFormat(_))
        ));
        Ok(())
    }

    #[test]
    fn renders_partial_item_skins_swap_icons_mannequins_and_base_character_states() -> Result<()> {
        use crate::anim::{
            encode_dyn,
            test_support::{make_anim_bin, make_build_bin, make_solid_tex, zip},
        };

        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        for dir in [
            "scripts/prefabs",
            "scripts/screens/redux",
            "anim/dynamic",
            "bigportraits",
        ] {
            fs::create_dir_all(data.join(dir))?;
        }
        fs::write(
            data.join("scripts/screens/redux/scrapbookdata.lua"),
            r#"return {
                lamp = {
                    prefab = "lamp",
                    build = "lamp_base",
                    bank = "lamp",
                    anim = "idle",
                    overridesymbol = { "meter", "lamp_meter", "10" },
                }
            }"#,
        )?;
        fs::write(
            data.join("scripts/prefabs/skinprefabs.lua"),
            r#"
                CreatePrefabSkin("lamp_fancy", { type = "item", base_prefab = "lamp" })
                CreatePrefabSkin("wilson_none", {
                    type = "base",
                    skins = { normal_skin = "wilson", ghost_skin = "ghost_wilson_build" },
                })
            "#,
        )?;
        fs::write(
            data.join("scripts/clothing.lua"),
            r#"CLOTHING = {
                body_coat = {
                    type = "body",
                    symbol_hides = { "arm" },
                    symbol_overrides_by_character = { default = { torso = "torso_wilson" } },
                }
            }"#,
        )?;
        fs::write(
            data.join("scripts/beefalo_clothing.lua"),
            r#"BEEFALO_CLOTHING = { beefalo_body_beast = { type = "beef_body" } }"#,
        )?;
        fs::write(
            data.join("scripts/misc_items.lua"),
            r#"MISC_ITEMS = { wilson_beard_ice = { type = "beard" } }"#,
        )?;

        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let blue = [0, 0, 255, 255];
        let cyan = [0, 255, 255, 255];
        // Bigportrait atlas element with the same key (`wilson_none.tex`) must not hijack `variant="icon"`.
        fs::write(
            data.join("bigportraits/wilson_none.xml"),
            r#"<Atlas><Texture filename="wilson_none.tex"/><Elements><Element name="wilson_none.tex" u1="0" u2="1" v1="0" v2="1"/></Elements></Atlas>"#,
        )?;
        fs::write(
            data.join("bigportraits/wilson_none.tex"),
            make_solid_tex(blue),
        )?;
        // Base lamp (red) + unskinned meter (blue); fancy skin (green) only overrides `cap` and `10`.
        fs::write(
            data.join("anim/lamp_base.zip"),
            zip(&[
                ("build.bin", &make_build_bin("lamp_base", &["base", "cap"])),
                (
                    "anim.bin",
                    &make_anim_bin(
                        "lamp",
                        "idle",
                        &[("meter", 32.0), ("cap", 16.0), ("base", 0.0)],
                    ),
                ),
                ("atlas-0.tex", &make_solid_tex(red)),
            ]),
        )?;
        fs::write(
            data.join("anim/lamp_meter.zip"),
            zip(&[
                ("build.bin", &make_build_bin("lamp_meter", &["10"])),
                ("atlas-0.tex", &make_solid_tex(blue)),
            ]),
        )?;
        fs::write(
            data.join("anim/dynamic/lamp_fancy.zip"),
            zip(&[(
                "build.bin",
                &make_build_bin("lamp_fancy", &["cap", "10", "SWAP_ICON"]),
            )]),
        )?;
        fs::write(
            data.join("anim/dynamic/lamp_fancy.dyn"),
            encode_dyn(&zip(&[("atlas-0.tex", &make_solid_tex(green))])),
        )?;
        // Wilson + Ghost + Beefalo mannequins and dynamic skins.
        fs::write(
            data.join("anim/wilson.zip"),
            zip(&[
                (
                    "build.bin",
                    &make_build_bin("wilson", &["torso", "arm", "beard", "SWAP_ICON"]),
                ),
                ("atlas-0.tex", &make_solid_tex(red)),
            ]),
        )?;
        fs::write(
            data.join("anim/player_idles.zip"),
            zip(&[(
                "anim.bin",
                &make_anim_bin(
                    "wilson",
                    "idle_loop",
                    &[("beard", 32.0), ("arm", 16.0), ("torso", 0.0)],
                ),
            )]),
        )?;
        fs::write(
            data.join("anim/ghost_wilson_build.zip"),
            zip(&[
                (
                    "build.bin",
                    &make_build_bin("ghost_wilson_build", &["torso"]),
                ),
                ("atlas-0.tex", &make_solid_tex(cyan)),
            ]),
        )?;
        fs::write(
            data.join("anim/player_ghost_withhat.zip"),
            zip(&[(
                "anim.bin",
                &make_anim_bin("ghost", "idle", &[("torso", 0.0)]),
            )]),
        )?;
        fs::write(
            data.join("anim/beefalo_build.zip"),
            zip(&[
                ("build.bin", &make_build_bin("beefalo_build", &["body"])),
                ("atlas-0.tex", &make_solid_tex(red)),
            ]),
        )?;
        fs::write(
            data.join("anim/beefalo_basic.zip"),
            zip(&[(
                "anim.bin",
                &make_anim_bin("beefalo", "idle_loop", &[("body", 0.0)]),
            )]),
        )?;
        for (name, syms, color) in [
            ("body_coat", &["torso_wilson", "SWAP_ICON"][..], green),
            ("wilson_beard_ice", &["beard_long", "SWAP_ICON"][..], cyan),
            ("beefalo_body_beast", &["body", "SWAP_ICON"][..], blue),
        ] {
            fs::write(
                data.join(format!("anim/dynamic/{name}.zip")),
                zip(&[("build.bin", &make_build_bin(name, syms))]),
            )?;
            fs::write(
                data.join(format!("anim/dynamic/{name}.dyn")),
                encode_dyn(&zip(&[("atlas-0.tex", &make_solid_tex(color))])),
            )?;
        }

        let store = AssetStore::open(root.path())?;
        // Base skin `variant="icon"` renders `SWAP_ICON` (red), not the bigportrait atlas (blue).
        let base_icon = decode_bitmap(&store.render_with(
            "wilson_none",
            &RenderOptions {
                variant: RenderVariant::Icon,
                ..Default::default()
            },
        )?)?;
        assert_eq!(base_icon.dimensions(), (16, 16));
        assert_eq!(base_icon.get_pixel(8, 8).0, red);
        // `variant="auto"` still uses the bigportrait (blue).
        assert_eq!(
            decode_bitmap(&store.render("wilson_none")?)?
                .get_pixel(4, 4)
                .0,
            blue
        );
        // Partial item skin keeps base `base` (red), skins `cap` and `meter` ("10") to green.
        let lamp_anim = decode_bitmap(&store.render_with(
            "lamp_fancy",
            &RenderOptions {
                variant: RenderVariant::Anim,
                ..Default::default()
            },
        )?)?;
        assert_eq!(lamp_anim.get_pixel(24, 24).0, red);
        assert_eq!(lamp_anim.get_pixel(40, 24).0, green);
        assert_eq!(lamp_anim.get_pixel(56, 24).0, green);

        // SWAP_ICON fallback works in both Auto and Icon modes.
        for (key, color) in [
            ("lamp_fancy", green),
            ("body_coat", green),
            ("wilson_beard_ice", cyan),
            ("beefalo_body_beast", blue),
        ] {
            let icon = decode_bitmap(&store.render(key)?)?;
            assert_eq!(icon.dimensions(), (16, 16), "{key}");
            assert_eq!(icon.get_pixel(8, 8).0, color, "{key}");
        }

        // Clothing composites onto wilson, applies default_symbol_overrides & hides `arm`.
        let coat = decode_bitmap(&store.render_with(
            "body_coat",
            &RenderOptions {
                variant: RenderVariant::Anim,
                ..Default::default()
            },
        )?)?;
        assert_eq!(coat.get_pixel(24, 24).0, green);
        assert_eq!(coat.get_pixel(40, 24).0, [0, 0, 0, 0]);
        assert_eq!(coat.get_pixel(56, 24).0, red);

        // Beard composites onto wilson with `beard_long` mapped to `beard`.
        let beard = decode_bitmap(&store.render_with(
            "wilson_beard_ice",
            &RenderOptions {
                variant: RenderVariant::Anim,
                ..Default::default()
            },
        )?)?;
        assert_eq!(beard.get_pixel(24, 24).0, red);
        assert_eq!(beard.get_pixel(56, 24).0, cyan);

        // Beefalo clothing composites onto beefalo_build / beefalo bank.
        let beef = decode_bitmap(&store.render_with(
            "beefalo_body_beast",
            &RenderOptions {
                variant: RenderVariant::Anim,
                ..Default::default()
            },
        )?)?;
        assert_eq!(beef.get_pixel(24, 24).0, blue);

        // Base character key ("wilson") resolves states via "wilson_none".
        let ghost = decode_bitmap(&store.render_with(
            "wilson",
            &RenderOptions {
                state: Some("ghost_skin".into()),
                ..Default::default()
            },
        )?)?;
        assert_eq!(ghost.get_pixel(24, 24).0, cyan);
        Ok(())
    }
}

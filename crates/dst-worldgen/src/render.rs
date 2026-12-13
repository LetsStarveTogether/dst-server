use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::str::FromStr;

use anyhow::{Context, Result, bail, ensure};
use image::{Rgb, RgbImage};
use serde::{Deserialize, Serialize};

use crate::{MapLayer, MapView, TILE_SCALE};

mod metadata;
mod origin;
mod overlays;
pub use origin::ImageOrigin;

const MAX_PIXELS: u64 = 64 * 1024 * 1024;
// Even a single tile must fit the bitmap budget.
const MAX_SCALE: u32 = MAX_PIXELS.isqrt() as u32 / TILE_SCALE;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Svg,
    Png,
    WebP,
}

impl FromStr for ImageFormat {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "svg" => Ok(Self::Svg),
            "png" => Ok(Self::Png),
            "webp" => Ok(Self::WebP),
            _ => bail!("unknown map image format {value:?}"),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RenderOptions {
    /// PNG or WebP pixels per world unit. Defaults to 1, the minimum.
    pub scale: Option<u32>,
    /// Omit for the default preset. An empty set draws just the terrain and named prefabs.
    pub layers: Option<BTreeSet<MapLayer>>,
    pub exclude: BTreeSet<MapLayer>,
    pub prefabs: BTreeSet<String>,
    pub patch: Option<TilePatch>,
    /// Include the source view as CBOR in an SVG preview.
    pub embed_map: bool,
}

/// Check output settings before reading or generating a map.
pub fn validate_render_options(format: ImageFormat, options: &RenderOptions) -> Result<()> {
    ensure!(
        !options.exclude.contains(&MapLayer::Terrain),
        "terrain is the base layer"
    );
    ensure!(
        !options.embed_map || format == ImageFormat::Svg,
        "map embedding requires SVG output"
    );
    if let Some(scale) = options.scale {
        ensure!(
            format != ImageFormat::Svg,
            "scale requires PNG or WebP output"
        );
        ensure!(scale > 0, "scale must be a positive integer");
        ensure!(scale <= MAX_SCALE, "image scale is too large");
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TilePatch {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub tiles: PatchTiles,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum PatchTiles {
    Names(Vec<String>),
    Indexed {
        #[serde(deserialize_with = "tile_palette")]
        palette: BTreeMap<u16, String>,
        indices: Vec<u16>,
    },
}

fn tile_palette<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<BTreeMap<u16, String>, D::Error> {
    use serde::de::Error;
    let mut palette = BTreeMap::new();
    for (key, name) in crate::codec::unique_map::<_, String, String>(input)? {
        let id = key.parse::<u16>().map_err(D::Error::custom)?;
        if palette.insert(id, name).is_some() {
            return Err(D::Error::custom(format!(
                "duplicate patch palette index {id}"
            )));
        }
    }
    Ok(palette)
}

struct Preview<'a> {
    rect: &'a TilePatch,
    tiles: Vec<u16>,
}

impl TilePatch {
    fn resolve<'a>(&'a self, map: &MapView) -> Result<Preview<'a>> {
        ensure!(
            self.width > 0
                && self.height > 0
                && self
                    .x
                    .checked_add(self.width)
                    .is_some_and(|end| end <= map.width)
                && self
                    .y
                    .checked_add(self.height)
                    .is_some_and(|end| end <= map.height),
            "tile patch is outside the map"
        );
        let names: BTreeMap<_, _> = map
            .tile_names
            .iter()
            .map(|(&id, name)| (name.as_str(), id))
            .collect();
        let resolve = |name: &str| {
            names
                .get(name)
                .copied()
                .with_context(|| format!("unknown map tile {name:?}"))
        };
        let count = u64::from(self.width) * u64::from(self.height);
        let tiles = match &self.tiles {
            PatchTiles::Names(values) => {
                ensure!(
                    values.len() as u64 == count,
                    "patch length does not match its dimensions"
                );
                values
                    .iter()
                    .map(|name| resolve(name))
                    .collect::<Result<_>>()?
            }
            PatchTiles::Indexed { palette, indices } => {
                ensure!(
                    indices.len() as u64 == count,
                    "patch length does not match its dimensions"
                );
                let palette = palette
                    .iter()
                    .map(|(&id, name)| Ok((id, resolve(name)?)))
                    .collect::<Result<BTreeMap<_, _>>>()?;
                indices
                    .iter()
                    .map(|i| {
                        palette
                            .get(i)
                            .copied()
                            .with_context(|| format!("missing patch palette index {i}"))
                    })
                    .collect::<Result<_>>()?
            }
        };
        Ok(Preview { rect: self, tiles })
    }
}

impl Preview<'_> {
    fn tile(&self, x: u32, y: u32) -> Option<u16> {
        let x = x.checked_sub(self.rect.x)?;
        let y = y.checked_sub(self.rect.y)?;
        (x < self.rect.width && y < self.rect.height)
            .then(|| self.tiles[y as usize * self.rect.width as usize + x as usize])
    }
}

// Stable across worlds even when a Mod receives a different local terrain ID.
fn color(name: Option<&str>) -> [u8; 3] {
    match name {
        None => [220, 65, 205],
        Some("IMPASSABLE" | "INVALID") => [28, 33, 40],
        Some("GRASS") => [113, 152, 73],
        Some("FOREST" | "DECIDUOUS") => [64, 108, 63],
        Some("SAVANNA") => [201, 178, 93],
        Some("MARSH") => [112, 80, 107],
        Some("ROCKY" | "CAVE") => [132, 132, 127],
        Some("DIRT" | "ROAD") => [146, 112, 78],
        Some("MUD" | "FUNGUS") => [115, 90, 72],
        Some("SANDY" | "BEACH" | "SHELLBEACH") => [225, 202, 146],
        Some("OCEAN_COASTAL" | "OCEAN_COASTAL_SHORE") => [89, 165, 178],
        Some("OCEAN_SWELL") => [62, 123, 157],
        Some(name) if name.starts_with("OCEAN_") => [44, 85, 135],
        Some(name) => {
            let hash = name.bytes().fold(2166136261u32, |h, b| {
                (h ^ u32::from(b)).wrapping_mul(16777619)
            });
            let [r, g, b, _] = hash.to_le_bytes();
            [64 + r / 2, 64 + g / 2, 64 + b / 2]
        }
    }
}

trait Overlay {
    fn scale(&self) -> u32 {
        1
    }
    fn begin_layer(&mut self, _layer: MapLayer) {}
    fn begin_prefab(&mut self, _name: &str) {}
    fn end_group(&mut self) {}
    fn line(&mut self, points: &[[f64; 2]], color: [u8; 3]);
    fn square(&mut self, point: [f64; 2], size: u32, color: [u8; 3]);
}

impl MapView {
    /// Continuous coordinates from the top left at 1 pixel per world unit, with +z up.
    pub fn world_to_image(&self, x: f64, z: f64) -> [f64; 2] {
        // Native tile indices locate centers, half a tile inside the image edges.
        let half = f64::from(TILE_SCALE) / 2.0;
        [
            (f64::from(self.width) + 1.0) * half + x,
            (f64::from(self.height) - 1.0) * half - z,
        ]
    }

    pub fn render(&self, format: ImageFormat, options: &RenderOptions) -> Result<Vec<u8>> {
        validate_render_options(format, options)?;
        self.validate_terrain()?;
        let scale = options.scale.unwrap_or(1);
        let tile_size = TILE_SCALE * scale;
        let width = self
            .width
            .checked_mul(tile_size)
            .context("scaled image is too wide")?;
        let height = self
            .height
            .checked_mul(tile_size)
            .context("scaled image is too tall")?;
        let patch = options
            .patch
            .as_ref()
            .map(|p| p.resolve(self))
            .transpose()?;
        let description = ImageOrigin::describe(&self.origin, patch.is_some())?;
        let tile = |x: u32, row: u32| {
            let y = self.height - 1 - row;
            patch
                .as_ref()
                .and_then(|p| p.tile(x, y))
                .unwrap_or_else(|| self.tiles[y as usize * self.width as usize + x as usize])
        };
        if format == ImageFormat::Svg {
            let mut paths = BTreeMap::<u16, String>::new();
            for y in 0..self.height {
                let mut x = 0;
                while x < self.width {
                    let id = tile(x, y);
                    let start = x;
                    x += 1;
                    while x < self.width && tile(x, y) == id {
                        x += 1;
                    }
                    let n = x - start;
                    write!(paths.entry(id).or_default(), "M{start} {y}h{n}v1h-{n}z")?;
                }
            }
            let mut svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">"#
            );
            write!(
                svg,
                "<desc>{}</desc>",
                quick_xml::escape::partial_escape(&description)
            )?;
            if options.embed_map {
                metadata::write(&mut svg, self)?;
            }
            write!(svg, r#"<g id="terrain" transform="scale({TILE_SCALE})">"#)?;
            for (id, path) in paths {
                let [r, g, b] = color(self.tile_names.get(&id).map(String::as_str));
                write!(
                    svg,
                    r##"<path data-tile-id="{id}" fill="#{r:02x}{g:02x}{b:02x}" d="{path}"/>"##
                )?;
            }
            svg.push_str("</g>");
            self.overlays(options, &mut svg)?;
            svg.push_str("</svg>");
            ensure!(
                !options.embed_map || svg.len() <= crate::MAX_SAVE_BYTES,
                "embedded SVG exceeds the file size limit"
            );
            return Ok(svg.into_bytes());
        }

        ensure!(
            u64::from(width) * u64::from(height) <= MAX_PIXELS,
            "scaled image exceeds 64 megapixels"
        );
        let encode = if format == ImageFormat::WebP {
            ensure!(
                width.max(height) <= 16_384,
                "WebP dimensions cannot exceed 16384 pixels"
            );
            origin::webp_image
        } else {
            origin::png_image
        };
        let mut palette = vec![color(None); usize::from(u16::MAX) + 1];
        for (&id, name) in &self.tile_names {
            palette[usize::from(id)] = color(Some(name));
        }
        let mut image = RgbImage::new(width, height);
        let (pixels, _) = image.as_chunks_mut::<3>();
        for (y, row) in pixels.chunks_exact_mut(width as usize).enumerate() {
            let row_index = y as u32 / tile_size;
            for (x, span) in row.chunks_exact_mut(tile_size as usize).enumerate() {
                span.fill(palette[usize::from(tile(x as u32, row_index))]);
            }
        }
        let mut raster = Raster { image, scale };
        self.overlays(options, &mut raster)?;
        encode(&raster.image, description)
    }
}

fn road_color(major: bool) -> [u8; 3] {
    if major {
        [215, 189, 139]
    } else {
        [164, 139, 104]
    }
}

impl Overlay for String {
    fn begin_layer(&mut self, layer: MapLayer) {
        write!(self, "<g id={}>", serde_json::to_string(&layer).unwrap()).unwrap();
    }

    fn begin_prefab(&mut self, name: &str) {
        let name = quick_xml::escape::escape(name);
        write!(self, r#"<g data-prefab="{name}"><title>{name}</title>"#).unwrap();
    }

    fn end_group(&mut self) {
        self.push_str("</g>");
    }

    fn line(&mut self, points: &[[f64; 2]], color: [u8; 3]) {
        if points.len() < 2 {
            return;
        }
        let [r, g, b] = color;
        write!(
            self,
            r##"<polyline fill="none" stroke="#{r:02x}{g:02x}{b:02x}" points=""##
        )
        .unwrap();
        for [x, y] in points {
            write!(self, "{x},{y} ").unwrap();
        }
        self.push_str("\"/>");
    }
    fn square(&mut self, [x, y]: [f64; 2], size: u32, color: [u8; 3]) {
        let [r, g, b] = color;
        let half = f64::from(size) / 2.0;
        let (x, y) = (x - half, y - half);
        write!(
            self,
            r##"<rect x="{x}" y="{y}" width="{size}" height="{size}" fill="#{r:02x}{g:02x}{b:02x}"/>"##
        )
        .unwrap();
    }
}

struct Raster {
    image: RgbImage,
    scale: u32,
}

impl Raster {
    // Round toward +x and +z on pixel boundaries to preserve native tile ownership.
    fn paint(&mut self, x: f64, y: f64, [width, height]: [u32; 2], color: [u8; 3]) {
        let left = (x - f64::from(width - 1) / 2.0).floor();
        let top = (y - f64::from(height - 1) / 2.0).ceil() - 1.0;
        let right = ((left + f64::from(width)) as u32).min(self.image.width());
        let bottom = ((top + f64::from(height)) as u32).min(self.image.height());
        for row in top as u32..bottom {
            for col in left as u32..right {
                self.image.put_pixel(col, row, Rgb(color));
            }
        }
    }
}

impl Overlay for Raster {
    fn scale(&self) -> u32 {
        self.scale
    }

    fn line(&mut self, points: &[[f64; 2]], color: [u8; 3]) {
        for &[mut a, mut b] in points.array_windows() {
            if a == b {
                continue;
            }
            // Iterate only the visible part of the dominant axis, even for Mod coordinates far outside the map.
            let vertical = (b[1] - a[1]).abs() > (b[0] - a[0]).abs();
            let axis = usize::from(vertical);
            let other = 1 - axis;
            if a[axis] > b[axis] {
                std::mem::swap(&mut a, &mut b);
            }
            let (limit, brush) = if vertical {
                (self.image.height(), [self.scale, 1])
            } else {
                (self.image.width(), [1, self.scale])
            };
            // Pixel centers alone can miss the tile containing a diagonal endpoint.
            for [x, y] in [a, b] {
                self.paint(x, y, brush, color);
            }
            let first = (a[axis] - 0.5).ceil() as u32;
            let end = (b[axis] - 0.5).ceil() as u32;
            for i in first..end.min(limit) {
                let center = f64::from(i) + 0.5;
                let t = (center - a[axis]) / (b[axis] - a[axis]);
                let j = a[other] + (b[other] - a[other]) * t;
                let (x, y) = if vertical { (j, center) } else { (center, j) };
                self.paint(x, y, brush, color);
            }
        }
    }
    fn square(&mut self, [x, y]: [f64; 2], size: u32, color: [u8; 3]) {
        self.paint(x, y, [self.scale * size; 2], color);
    }
}

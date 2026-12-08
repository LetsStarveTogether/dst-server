use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::str::FromStr;

use anyhow::{Context, Result, bail, ensure};
use image::{Rgb, RgbImage};
use serde::{Deserialize, Serialize};

use crate::{Layer, MapView};

mod metadata;
mod origin;
pub use origin::ImageOrigin;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Svg,
    Png,
    #[serde(alias = "jpg")]
    Jpeg,
}

impl FromStr for ImageFormat {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "svg" => Ok(Self::Svg),
            "png" => Ok(Self::Png),
            "jpg" | "jpeg" => Ok(Self::Jpeg),
            _ => bail!("unknown map image format {value:?}"),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RenderOptions {
    pub roads: bool,
    pub prefabs: BTreeSet<String>,
    pub patch: Option<TilePatch>,
    /// Include the source view as CBOR in an SVG preview.
    pub embed_map: bool,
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

fn project(view: &MapView, point: &[f64; 2]) -> Result<[f64; 2]> {
    ensure!(
        point.iter().all(|v| v.is_finite()),
        "non-finite map coordinate"
    );
    Ok(view.world_to_image(point[0], point[1]))
}

trait Overlay {
    fn road(&mut self, points: &[[f64; 2]], major: bool);
    fn marker(&mut self, point: [f64; 2]);
}

impl MapView {
    fn overlays(&self, options: &RenderOptions, output: &mut impl Overlay) -> Result<()> {
        if options.roads {
            let Layer::Present(roads) = &self.roads else {
                bail!("roads are unavailable in this map view")
            };
            for road in roads.values() {
                let points = road
                    .points
                    .iter()
                    .map(|p| project(self, p))
                    .collect::<Result<Vec<_>>>()?;
                output.road(&points, road.weight == 3.0);
            }
        }
        for prefab in &options.prefabs {
            let Some(Layer::Present(entities)) = self.entities.get(prefab) else {
                bail!("prefab {prefab:?} is unavailable in this map view")
            };
            for entity in entities {
                output.marker(project(self, &[entity.x, entity.z])?);
            }
        }
        Ok(())
    }

    pub fn render(&self, format: ImageFormat, options: &RenderOptions) -> Result<Vec<u8>> {
        ensure!(
            !options.embed_map || format == ImageFormat::Svg,
            "map embedding requires SVG output"
        );
        self.validate_terrain()?;
        let patch = options
            .patch
            .as_ref()
            .map(|p| p.resolve(self))
            .transpose()?;
        let description = ImageOrigin::describe(&self.origin, patch.is_some())?;
        let tile = |x: u32, y: u32| {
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
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}">"#,
                self.width, self.height, self.width, self.height
            );
            write!(
                svg,
                "<desc>{}</desc>",
                quick_xml::escape::partial_escape(&description)
            )?;
            if options.embed_map {
                metadata::write(&mut svg, self)?;
            }
            for (id, path) in paths {
                let [r, g, b] = color(self.tile_names.get(&id).map(String::as_str));
                write!(
                    svg,
                    r##"<path data-tile-id="{id}" fill="#{r:02x}{g:02x}{b:02x}" d="{path}"/>"##
                )?;
            }
            self.overlays(options, &mut svg)?;
            svg.push_str("</svg>");
            ensure!(
                !options.embed_map || svg.len() <= crate::MAX_SAVE_BYTES,
                "embedded SVG exceeds the file size limit"
            );
            return Ok(svg.into_bytes());
        }

        let unknown = color(None);
        let length = self
            .tile_names
            .last_key_value()
            .map_or(0, |(&id, _)| usize::from(id) + 1);
        let mut palette = vec![unknown; length];
        for (&id, name) in &self.tile_names {
            palette[usize::from(id)] = color(Some(name));
        }
        let rgb = |id: u16| palette.get(usize::from(id)).copied().unwrap_or(unknown);
        let mut image = RgbImage::from_fn(self.width, self.height, |x, y| Rgb(rgb(tile(x, y))));
        self.overlays(options, &mut image)?;
        match format {
            ImageFormat::Png => origin::png_image(&image, description),
            ImageFormat::Jpeg => origin::jpeg_image(&image, &description),
            ImageFormat::Svg => unreachable!(),
        }
    }
}

const MARKER: [u8; 3] = [221, 62, 46];
fn road_color(major: bool) -> [u8; 3] {
    if major {
        [215, 189, 139]
    } else {
        [164, 139, 104]
    }
}

impl Overlay for String {
    fn road(&mut self, points: &[[f64; 2]], major: bool) {
        if points.len() < 2 {
            return;
        }
        let [r, g, b] = road_color(major);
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
    fn marker(&mut self, [x, y]: [f64; 2]) {
        let [r, g, b] = MARKER;
        write!(
            self,
            r##"<rect x="{x}" y="{y}" width="1" height="1" fill="#{r:02x}{g:02x}{b:02x}"/>"##
        )
        .unwrap();
    }
}

impl Overlay for RgbImage {
    fn road(&mut self, points: &[[f64; 2]], major: bool) {
        for &[mut a, mut b] in points.array_windows() {
            // Iterate only the visible part of the dominant axis, even for Mod coordinates far outside the map.
            let vertical = (b[1] - a[1]).abs() > (b[0] - a[0]).abs();
            let axis = usize::from(vertical);
            let other = 1 - axis;
            if a[axis] > b[axis] {
                std::mem::swap(&mut a, &mut b);
            }
            let limit = if vertical {
                self.height()
            } else {
                self.width()
            };
            let first = a[axis].floor().max(0.0);
            let last = b[axis].floor().min(f64::from(limit - 1));
            if first > last {
                continue;
            }
            let delta = b[axis] - a[axis];
            for i in first as u32..=last as u32 {
                let t = if delta == 0.0 {
                    0.0
                } else {
                    ((f64::from(i) + 0.5 - a[axis]) / delta).clamp(0.0, 1.0)
                };
                let j = a[other] * (1.0 - t) + b[other] * t;
                let (x, y) = if vertical {
                    (j, f64::from(i))
                } else {
                    (f64::from(i), j)
                };
                if x >= 0.0
                    && y >= 0.0
                    && x < f64::from(self.width())
                    && y < f64::from(self.height())
                {
                    self.put_pixel(x as u32, y as u32, Rgb(road_color(major)));
                }
            }
        }
    }
    fn marker(&mut self, [x, y]: [f64; 2]) {
        if x >= 0.0 && y >= 0.0 && x < f64::from(self.width()) && y < f64::from(self.height()) {
            self.put_pixel(x as u32, y as u32, Rgb(MARKER));
        }
    }
}

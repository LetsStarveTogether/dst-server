//! Bidirectional Klei Atlas `.xml` parser, sprite slicer, and Shelf packer.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    path::Path,
    range::Range,
};

use image::{GenericImage, GenericImageView, RgbaImage};
use quick_xml::{
    Reader, Writer, XmlVersion,
    events::{BytesDecl, BytesEnd, BytesStart, Event},
};
use serde::{Deserialize, Serialize};

use crate::{
    BitmapFormat, Error, Result,
    bitmap::bitmap_dimensions,
    decode_bitmap, encode_bitmap,
    io::{check_case_collisions, normalize_logical_path, validate_relative_path},
    ktex::{KtexEncodeOptions, check_image, encode_ktex},
};

const MAX_ATLAS_XML_BYTES: usize = 16 * 1024 * 1024;
const MAX_ATLAS_ELEMENTS: usize = 16_384;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtlasElement {
    pub name: String,
    pub variant: Option<String>,
    pub u1: f32,
    pub u2: f32,
    pub v1: f32,
    pub v2: f32,
}

impl AtlasElement {
    fn validate(&self) -> Result<()> {
        for uv in [self.u1, self.u2, self.v1, self.v2] {
            if !uv.is_finite() || !(0.0..=1.0).contains(&uv) {
                return Err(Error::invalid_format(format!(
                    "atlas element {:?} UV out of [0, 1] range: {uv}",
                    self.name
                )));
            }
        }
        if self.u1 > self.u2 || self.v1 > self.v2 {
            return Err(Error::invalid_format(format!(
                "atlas element {:?} has inverted UV bounds",
                self.name
            )));
        }
        Ok(())
    }

    fn pixels<'a>(&self, image: &'a RgbaImage) -> Result<Cow<'a, RgbaImage>> {
        self.validate()?;
        check_image(image)?;
        let (x, y, w, h) = element_pixel_box(image.width(), image.height(), self);
        if (w, h) == image.dimensions() {
            return Ok(Cow::Borrowed(image));
        }
        Ok(Cow::Owned(image.view(x, y, w, h).to_image()))
    }

    /// Crop this sprite from an already-decoded top-down atlas image.
    pub fn crop(&self, image: &RgbaImage) -> Result<RgbaImage> {
        Ok(self.pixels(image)?.into_owned())
    }

    /// Encode the sprite without copying a sheet that already fits it exactly.
    pub fn encode(&self, image: &RgbaImage, format: BitmapFormat) -> Result<Vec<u8>> {
        encode_bitmap(self.pixels(image)?.as_ref(), format)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Atlas {
    pub texture: String,
    pub elements: Vec<AtlasElement>,
}

pub(crate) const TEXTURE_EXTENSIONS: [&str; 3] = ["tex", "png", "webp"];

pub(crate) fn sprite_stem(name: &str) -> &str {
    let name = name.trim_start_matches("./");
    if let Some((stem, ext)) = name.rsplit_once('.')
        && TEXTURE_EXTENSIONS
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
    {
        return stem;
    }
    name
}

impl Atlas {
    // Terrain sheets repeat names and sometimes even (name, variant) pairs.
    pub(crate) fn sprite_names(&self) -> Vec<String> {
        let mut counts = HashMap::new();
        for el in &self.elements {
            *counts.entry(&el.name).or_insert(0) += 1;
        }
        let mut variants = HashMap::new();
        self.elements
            .iter()
            .map(|el| {
                let Some(variant) = el
                    .variant
                    .as_deref()
                    .filter(|v| !v.is_empty() && counts[&el.name] > 1)
                else {
                    return el.name.clone();
                };
                let n = variants.entry((&el.name, variant)).or_insert(0);
                *n += 1;
                let stem = sprite_stem(&el.name);
                let suffix = &el.name.trim_start_matches("./")[stem.len()..];
                if *n == 1 {
                    format!("{stem}_{variant}{suffix}")
                } else {
                    format!("{stem}_{variant}_{n}{suffix}")
                }
            })
            .collect()
    }

    /// Bitmap filenames in element order. Check for collisions before writing any sprite.
    pub fn sprite_filenames(&self, format: BitmapFormat) -> Result<Vec<String>> {
        let names: Vec<_> = self
            .sprite_names()
            .iter()
            .map(|name| format!("{}.{}", sprite_stem(name), format.extension()))
            .collect();
        check_case_collisions(names.iter().map(String::as_str))?;
        Ok(names)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtlasMatch {
    pub xml_path: String,
    pub tex_path: String,
    pub element: AtlasElement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtlasPackOptions {
    pub max_size: u32,
    pub padding: u32,
    pub half_texel_inset: bool,
    /// Leave at its default for PNG or WebP sheets.
    pub ktex: KtexEncodeOptions,
}

impl AtlasPackOptions {
    pub const MAX_ELEMENTS: usize = MAX_ATLAS_ELEMENTS;
    pub const MAX_INPUT_BYTES: usize = 256 * 1024 * 1024;
}

impl Default for AtlasPackOptions {
    fn default() -> Self {
        Self {
            max_size: 4096,
            padding: 4,
            half_texel_inset: true,
            ktex: KtexEncodeOptions::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PackedAtlas {
    pub atlas: Atlas,
    pub xml: String,
    pub image_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Parse a Klei `<Atlas>` XML document.
pub fn parse_atlas(xml: &str) -> Result<Atlas> {
    parse_atlas_source(xml.as_bytes())?
        .map(|(atlas, _)| atlas)
        .ok_or_else(|| Error::invalid_format("expected an <Atlas> root"))
}

fn xml_error(err: impl std::fmt::Display) -> Error {
    Error::invalid_format(format!("parse atlas XML: {err}"))
}

// Skip unrelated XML while preserving the exact filename span for texture conversion.
pub(crate) fn parse_atlas_source(xml: &[u8]) -> Result<Option<(Atlas, Range<usize>)>> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(true);
    reader.config_mut().expand_empty_elements = true;
    let mut opened = false;
    let mut closed = false;
    let mut texture = None;
    let mut elements = Vec::new();
    loop {
        let e = match reader.read_event().map_err(xml_error)? {
            Event::Start(e) if !closed => e,
            Event::Start(_) | Event::Text(_) if closed => {
                return Err(Error::invalid_format("unexpected content after </Atlas>"));
            }
            Event::End(e) if e.name().as_ref().eq_ignore_ascii_case("Atlas") => {
                closed = true;
                continue;
            }
            Event::Eof if !opened => return Ok(None),
            Event::Eof if !closed => return Err(Error::invalid_format("unclosed <Atlas>")),
            Event::Eof => break,
            _ => continue,
        };
        let tag = e.name();
        if !opened {
            if !tag.as_ref().eq_ignore_ascii_case("Atlas") {
                return Ok(None);
            }
            if xml.len() > MAX_ATLAS_XML_BYTES {
                return Err(Error::limit(
                    "atlas xml",
                    MAX_ATLAS_XML_BYTES as u64,
                    xml.len() as u64,
                ));
            }
            opened = true;
        } else if tag.as_ref().eq_ignore_ascii_case("Atlas") {
            return Err(Error::invalid_format("nested atlas"));
        }

        if tag.as_ref().eq_ignore_ascii_case("Texture") {
            if texture.is_some() {
                return Err(Error::invalid_format("multiple atlas textures"));
            }
            for attr in e.attributes() {
                let attr = attr.map_err(xml_error)?;
                if !attr.key.as_ref().eq_ignore_ascii_case("filename") {
                    continue;
                }
                if texture.is_some() {
                    return Err(Error::invalid_format("duplicate texture filename"));
                }
                let val = attr
                    .normalized_value(XmlVersion::Implicit1_0)
                    .map_err(xml_error)?;
                let range = xml
                    .subslice_range(attr.value.as_bytes())
                    .ok_or_else(|| Error::invalid_format("invalid atlas filename span"))?;
                texture = Some((normalize_logical_path(&val)?.to_owned(), range));
            }
            if texture.is_none() {
                return Err(Error::invalid_format("missing atlas texture filename"));
            }
        } else if tag.as_ref().eq_ignore_ascii_case("Element") {
            if elements.len() >= MAX_ATLAS_ELEMENTS {
                return Err(Error::limit(
                    "atlas elements",
                    MAX_ATLAS_ELEMENTS as u64,
                    (elements.len() + 1) as u64,
                ));
            }
            elements.push(parse_element(&e)?);
        } else {
            for attr in e.attributes() {
                attr.map_err(xml_error)?;
            }
        }
    }

    let (texture, range) = texture
        .ok_or_else(|| Error::invalid_format("atlas XML missing <Texture filename=.../>"))?;
    Ok(Some((Atlas { texture, elements }, range)))
}

fn parse_element(e: &BytesStart<'_>) -> Result<AtlasElement> {
    let mut name = None;
    let mut variant = None;
    let (mut u1, mut u2, mut v1, mut v2) = (None, None, None, None);
    for attr in e.attributes() {
        let attr = attr.map_err(xml_error)?;
        let value = attr
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(xml_error)?;
        match attr.key.as_ref() {
            "name" => name = Some(value.into_owned()),
            "variant" => variant = Some(value.into_owned()),
            "u1" => u1 = Some(parse_uv(&value)?),
            "u2" => u2 = Some(parse_uv(&value)?),
            "v1" => v1 = Some(parse_uv(&value)?),
            "v2" => v2 = Some(parse_uv(&value)?),
            _ => {}
        }
    }
    let (Some(name), Some(u1), Some(u2), Some(v1), Some(v2)) = (name, u1, u2, v1, v2) else {
        return Err(Error::invalid_format(
            "atlas <Element> missing required name/u1/u2/v1/v2 attributes",
        ));
    };
    let element = AtlasElement {
        name,
        variant,
        u1,
        u2,
        v1,
        v2,
    };
    element.validate()?;
    Ok(element)
}

fn validate_texture_filename(name: &str) -> Result<()> {
    validate_relative_path(name, "atlas texture filename")
}

fn parse_uv(raw: &str) -> Result<f32> {
    raw.trim()
        .parse()
        .map_err(|_| Error::invalid_format(format!("invalid atlas UV value: {raw:?}")))
}

/// Serialize a Klei `<Atlas>` XML document.
pub fn render_atlas_xml(atlas: &Atlas) -> Result<String> {
    validate_texture_filename(&atlas.texture)?;
    let mut writer = Writer::new_with_indent(Vec::new(), ' ', 2);
    writer.write_event(Event::Decl(BytesDecl::new("1.0", Some("utf-8"), None)))?;
    writer.write_event(Event::Start(BytesStart::new("Atlas")))?;

    let mut tex = BytesStart::new("Texture");
    tex.push_attribute(("filename", atlas.texture.as_str()));
    writer.write_event(Event::Empty(tex))?;

    writer.write_event(Event::Start(BytesStart::new("Elements")))?;
    for el in &atlas.elements {
        el.validate()?;
        let mut node = BytesStart::new("Element");
        node.push_attribute(("name", el.name.as_str()));
        if let Some(variant) = &el.variant {
            node.push_attribute(("variant", variant.as_str()));
        }
        let u1 = format_uv(el.u1);
        let u2 = format_uv(el.u2);
        let v1 = format_uv(el.v1);
        let v2 = format_uv(el.v2);
        node.push_attribute(("u1", u1.as_str()));
        node.push_attribute(("u2", u2.as_str()));
        node.push_attribute(("v1", v1.as_str()));
        node.push_attribute(("v2", v2.as_str()));
        writer.write_event(Event::Empty(node))?;
    }
    writer.write_event(Event::End(BytesEnd::new("Elements")))?;
    writer.write_event(Event::End(BytesEnd::new("Atlas")))?;

    let mut bytes = writer.into_inner();
    bytes.push(b'\n');
    String::from_utf8(bytes).map_err(|err| Error::invalid_format(err.to_string()))
}

fn format_uv(v: f32) -> String {
    format!("{v:.12}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

/// Export one named element from an already-decoded top-down atlas image.
pub fn slice_atlas_element(
    atlas: &Atlas,
    image: &RgbaImage,
    element: &str,
    format: BitmapFormat,
) -> Result<Vec<u8>> {
    let names = atlas.sprite_names();
    let index = names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(element))
        .or_else(|| {
            let stem = sprite_stem(element);
            names
                .iter()
                .position(|name| sprite_stem(name).eq_ignore_ascii_case(stem))
        })
        .ok_or_else(|| Error::not_found(format!("atlas element {element:?}")))?;
    atlas.elements[index].encode(image, format)
}

/// Export all elements in an atlas as bitmaps keyed by element name.
pub fn slice_atlas_all(
    atlas: &Atlas,
    image: &RgbaImage,
    format: BitmapFormat,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut out = BTreeMap::new();
    for (el, name) in atlas.elements.iter().zip(atlas.sprite_names()) {
        let std::collections::btree_map::Entry::Vacant(slot) = out.entry(name) else {
            return Err(Error::Conflict(format!(
                "duplicate atlas element name: {:?}",
                el.name
            )));
        };
        slot.insert(el.encode(image, format)?);
    }
    Ok(out)
}

fn element_pixel_box(width: u32, height: u32, el: &AtlasElement) -> (u32, u32, u32, u32) {
    let (w, h) = (f64::from(width), f64::from(height));
    // 1e-2 tolerance handles 6-decimal XML UV rounding at 4K+ and DST's 0.5px half-texel inset.
    let x0 = (f64::from(el.u1) * w + 1e-2)
        .floor()
        .clamp(0.0, (width - 1) as f64) as u32;
    let x1 = (f64::from(el.u2) * w - 1e-2)
        .ceil()
        .clamp(f64::from(x0 + 1), w) as u32;
    let y0 = ((1.0 - f64::from(el.v2)) * h + 1e-2)
        .floor()
        .clamp(0.0, (height - 1) as f64) as u32;
    let y1 = ((1.0 - f64::from(el.v1)) * h - 1e-2)
        .ceil()
        .clamp(f64::from(y0 + 1), h) as u32;
    (x0, y0, x1 - x0, y1 - y0)
}

struct Sprite<'a> {
    name: &'a str,
    bytes: &'a [u8],
    width: u32,
    height: u32,
}

/// Pack named PNG and WebP inputs into a power-of-two sheet.
/// The texture filename selects KTEX (`.tex`), PNG (`.png`), or WebP (`.webp`).
pub fn pack_atlas(
    inputs: &[(String, Vec<u8>)],
    texture_name: &str,
    opts: &AtlasPackOptions,
) -> Result<PackedAtlas> {
    if inputs.is_empty() {
        return Err(Error::invalid_format(
            "pack_atlas requires at least one image",
        ));
    }
    if inputs.len() > MAX_ATLAS_ELEMENTS {
        return Err(Error::limit(
            "atlas elements",
            MAX_ATLAS_ELEMENTS as u64,
            inputs.len() as u64,
        ));
    }
    validate_texture_filename(texture_name)?;
    let path = Path::new(texture_name);
    let bitmap_format = if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tex"))
    {
        None
    } else {
        let format = BitmapFormat::from_path(path)?;
        if opts.ktex != KtexEncodeOptions::default() {
            return Err(Error::invalid_format(
                "KTEX encoding options require a .tex output",
            ));
        }
        Some(format)
    };

    if !(16..=crate::ktex::MAX_TEXTURE_DIM).contains(&opts.max_size) {
        return Err(Error::invalid_format(format!(
            "atlas max_size must be in 16..={} (got {})",
            crate::ktex::MAX_TEXTURE_DIM,
            opts.max_size
        )));
    }
    if opts.padding > 1024 {
        return Err(Error::invalid_format("atlas padding must be in 0..=1024"));
    }
    let mut sprites = Vec::with_capacity(inputs.len());
    let mut seen_names = std::collections::HashSet::with_capacity(inputs.len());
    let mut max_w = 1u32;
    let mut max_h = 1u32;
    for (name, bytes) in inputs {
        if name.is_empty() || name.contains(['\0', '\r', '\n']) {
            return Err(Error::invalid_path(format!(
                "invalid sprite name: {name:?}"
            )));
        }
        if !seen_names.insert(sprite_stem(name).to_ascii_lowercase()) {
            return Err(Error::Conflict(format!(
                "duplicate atlas element name: {name:?}"
            )));
        }
        let (width, height) = bitmap_dimensions(bytes)?;
        max_w = max_w.max(width);
        max_h = max_h.max(height);
        sprites.push(Sprite {
            name,
            bytes,
            width,
            height,
        });
    }
    sprites.sort_unstable_by_key(|s| (std::cmp::Reverse((s.height, s.width)), s.name));

    let pad = opts.padding;
    // Largest power of two <= max_size guarantees strictly power-of-two atlas textures.
    let max_pot = 1u32 << (31 - opts.max_size.leading_zeros());
    let mut cand_w = max_w.next_power_of_two();
    let mut smallest_needed = max_w.max(max_h);

    type PackedLayout = (u32, u32, Vec<(u32, u32)>);
    let mut best_layout: Option<PackedLayout> = None;
    while cand_w <= max_pot {
        let pitch_ok = bitmap_format.is_some() || opts.ktex.format.pitch(cand_w).is_ok();
        if pitch_ok && let Some((used_h, coords)) = shelf_pack(&sprites, cand_w, pad) {
            let cand_h = used_h.max(1).next_power_of_two();
            smallest_needed = smallest_needed.max(cand_h);
            let area = u64::from(cand_w) * u64::from(cand_h);
            if cand_h <= max_pot && area <= crate::ktex::MAX_TEXTURE_PIXELS {
                let replace = best_layout
                    .as_ref()
                    .is_none_or(|(bw, bh, _)| area < u64::from(*bw) * u64::from(*bh));
                if replace {
                    best_layout = Some((cand_w, cand_h, coords));
                }
            }
        }
        let Some(next_w) = cand_w.checked_mul(2) else {
            break;
        };
        cand_w = next_w;
    }

    let (canvas_w, canvas_h, coords) = best_layout.ok_or_else(|| {
        Error::limit(
            "atlas canvas size",
            u64::from(max_pot),
            u64::from(smallest_needed.max(max_pot + 1)),
        )
    })?;

    let mut canvas = RgbaImage::new(canvas_w, canvas_h);
    let mut elements = Vec::with_capacity(sprites.len());
    for (sprite, (ox, oy)) in sprites.into_iter().zip(coords) {
        let (sw, sh) = (sprite.width, sprite.height);
        canvas
            .copy_from(&decode_bitmap(sprite.bytes)?, ox, oy)
            .map_err(|err| Error::invalid_format(format!("place sprite: {err}")))?;
        let ix = if opts.half_texel_inset && sw > 1 {
            0.5
        } else {
            0.0
        };
        let iy = if opts.half_texel_inset && sh > 1 {
            0.5
        } else {
            0.0
        };
        let (fw, fh) = (f64::from(canvas_w), f64::from(canvas_h));
        let u1 = ((f64::from(ox) + ix) / fw) as f32;
        let u2 = ((f64::from(ox + sw) - ix) / fw) as f32;
        let v1 = ((f64::from(canvas_h - oy - sh) + iy) / fh) as f32;
        let v2 = ((f64::from(canvas_h - oy) - iy) / fh) as f32;
        elements.push(AtlasElement {
            name: sprite.name.to_owned(),
            variant: None,
            u1,
            u2,
            v1,
            v2,
        });
    }
    elements.sort_by(|a, b| a.name.cmp(&b.name));

    let atlas = Atlas {
        texture: texture_name.to_string(),
        elements,
    };
    let xml = render_atlas_xml(&atlas)?;
    let image_bytes = match bitmap_format {
        Some(format) => encode_bitmap(&canvas, format)?,
        None => encode_ktex(canvas, &opts.ktex)?,
    };
    Ok(PackedAtlas {
        atlas,
        xml,
        image_bytes,
        width: canvas_w,
        height: canvas_h,
    })
}

fn shelf_pack(items: &[Sprite<'_>], width: u32, pad: u32) -> Option<(u32, Vec<(u32, u32)>)> {
    let mut x = 0u32;
    let mut y = 0u32;
    let mut shelf_h = 0u32;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let (sw, sh) = (item.width, item.height);
        if sw > width {
            return None;
        }
        let step_x = if x == 0 { sw } else { pad.checked_add(sw)? };
        if x.checked_add(step_x)? > width {
            y = y.checked_add(shelf_h)?.checked_add(pad)?;
            x = 0;
            shelf_h = 0;
        }
        let place_x = if x == 0 { 0 } else { x + pad };
        out.push((place_x, y));
        x = place_x + sw;
        shelf_h = shelf_h.max(sh);
    }
    Some((y.checked_add(shelf_h)?, out))
}

#[cfg(test)]
mod tests {
    use image::{ImageFormat, Rgb, RgbImage, Rgba};

    use super::*;
    use crate::ktex::{KtexDecodeOptions, PixelFormat, decode_atlas_texture};

    #[test]
    fn mixed_bitmaps_pack_and_slice_without_pixel_loss() {
        let mut rgb = Vec::new();
        RgbImage::from_pixel(13, 7, Rgb([0, 200, 50]))
            .write_to(&mut std::io::Cursor::new(&mut rgb), ImageFormat::Png)
            .unwrap();
        let tiny = RgbaImage::from_pixel(1, 1, Rgba([255, 0, 0, 128]));
        let icon = RgbaImage::from_pixel(64, 64, Rgba([20, 40, 240, 255]));
        let inputs = vec![
            (
                "tiny.tex".into(),
                encode_bitmap(&tiny, BitmapFormat::WebP).unwrap(),
            ),
            ("odd.tex".into(), rgb),
            (
                "icon.tex".into(),
                encode_bitmap(&icon, BitmapFormat::Png).unwrap(),
            ),
        ];
        let opts = AtlasPackOptions {
            max_size: 512,
            padding: 2,
            half_texel_inset: true,
            ktex: KtexEncodeOptions {
                format: PixelFormat::Rgba8,
                generate_mipmaps: false,
                ..Default::default()
            },
        };
        for (texture, expected) in [
            ("pack.tex", None),
            ("pack.png", Some(ImageFormat::Png)),
            ("pack.WEBP", Some(ImageFormat::WebP)),
        ] {
            let opts = if expected.is_some() {
                AtlasPackOptions {
                    ktex: KtexEncodeOptions::default(),
                    ..opts
                }
            } else {
                opts
            };
            let packed = pack_atlas(&inputs, texture, &opts).unwrap();
            if let Some(expected) = expected {
                assert_eq!(image::guess_format(&packed.image_bytes).unwrap(), expected);
            } else {
                assert!(packed.image_bytes.starts_with(b"KTEX"));
            }
            let parsed = parse_atlas(&packed.xml).unwrap();
            assert_eq!(parsed.texture, texture);
            assert_eq!(parsed.elements.len(), inputs.len());
            let decoded =
                decode_atlas_texture(&packed.image_bytes, &KtexDecodeOptions::default()).unwrap();
            let sliced = slice_atlas_all(&parsed, &decoded, BitmapFormat::WebP).unwrap();
            for (name, orig_bytes) in &inputs {
                assert_eq!(
                    image::guess_format(&sliced[name]).unwrap(),
                    ImageFormat::WebP
                );
                assert_eq!(
                    decode_bitmap(&sliced[name]).unwrap(),
                    decode_bitmap(orig_bytes).unwrap(),
                    "{name}"
                );
            }
            let png = slice_atlas_element(&parsed, &decoded, "tiny", BitmapFormat::Png).unwrap();
            assert_eq!(image::guess_format(&png).unwrap(), ImageFormat::Png);
            assert_eq!(decode_bitmap(&png).unwrap(), tiny);
        }
        assert!(pack_atlas(&inputs, "pack.jpg", &opts).is_err());
    }

    #[test]
    fn packed_sprites_must_fit_and_have_distinct_output_names() {
        let png = encode_bitmap(&RgbaImage::new(16, 16), BitmapFormat::Png).unwrap();
        let mut inputs = [("icon".into(), png.clone()), ("ICON.tex".into(), png)];
        let opts = AtlasPackOptions {
            max_size: 16,
            ..Default::default()
        };
        assert!(matches!(
            pack_atlas(&inputs, "sheet.tex", &opts),
            Err(Error::Conflict(_))
        ));
        inputs[1].0 = "./icon.png".into();
        assert!(matches!(
            pack_atlas(&inputs, "sheet.webp", &opts),
            Err(Error::Conflict(_))
        ));
        inputs[1].0 = "other".into();
        assert!(matches!(
            pack_atlas(&inputs, "sheet.tex", &opts),
            Err(Error::LimitExceeded { .. })
        ));
    }

    #[test]
    fn terrain_tiles_keep_default_and_repeated_variants() -> Result<()> {
        let atlas = parse_atlas(
            r#"<Atlas><Texture filename="forest.tex"/><Elements>
            <Element name="01" variant="a" u1="0" u2=".333333" v1="0" v2="1"/>
            <Element name="01" variant="" u1=".333333" u2=".666667" v1="0" v2="1"/>
            <Element name="01" variant="a" u1=".666667" u2="1" v1="0" v2="1"/>
        </Elements></Atlas>"#,
        )?;
        assert_eq!(parse_atlas(&render_atlas_xml(&atlas)?)?, atlas);
        let sheet = RgbaImage::from_fn(3, 1, |x, _| Rgba([x as u8, 0, 0, 255]));
        let format = BitmapFormat::Png;
        let tiles = slice_atlas_all(&atlas, &sheet, format)?;
        assert_eq!(
            atlas.sprite_filenames(format)?,
            ["01_a.png", "01.png", "01_a_2.png"]
        );
        for (x, name) in ["01_a", "01", "01_a_2"].into_iter().enumerate() {
            assert_eq!(decode_bitmap(&tiles[name])?.get_pixel(0, 0)[0], x as u8);
            assert_eq!(
                slice_atlas_element(&atlas, &sheet, name, format)?,
                tiles[name]
            );
        }
        Ok(())
    }

    #[test]
    fn slicing_in_memory_keeps_xml_names_while_disk_outputs_must_be_unique() {
        let xml = r#"<Atlas><Texture filename="./sheet.tex"/><Elements>
            <Element name="icon.tex" u1="0" u2="1" v1="0" v2="1"/>
            <Element name="icon.png" u1="0" u2="1" v1="0" v2="1"/>
        </Elements></Atlas>"#;
        let mut atlas = parse_atlas(xml).unwrap();
        assert_eq!(atlas.texture, "sheet.tex");
        let sheet = RgbaImage::new(1, 1);
        let format = BitmapFormat::WebP;
        let sprites = slice_atlas_all(&atlas, &sheet, format).unwrap();
        assert_eq!(sprites["icon.tex"], sprites["icon.png"]);
        assert!(matches!(
            atlas.sprite_filenames(format),
            Err(Error::Conflict(_))
        ));
        atlas.elements[1].name = "icon.tex".into();
        assert!(matches!(
            slice_atlas_all(&atlas, &sheet, format),
            Err(Error::Conflict(_))
        ));
    }

    #[test]
    fn rejects_atlas_texture_traversal_and_invalid_uv_crop() {
        for bad in [
            "<Atlas><Texture filename='../evil.tex'/></Atlas>",
            "<Atlas><Texture filename='a.tex'/>",
            "<Atlas><Texture filename='a.tex' filename='b.tex'/></Atlas>",
            "<Atlas><Texture filename='a.tex'/><Texture filename='b.tex'/></Atlas>",
            "<Other><Texture filename='a.tex'/></Other>",
        ] {
            assert!(parse_atlas(bad).is_err(), "{bad}");
        }

        let img = RgbaImage::new(4, 4);
        let nan_el = AtlasElement {
            name: "bad.tex".into(),
            variant: None,
            u1: 0.5,
            u2: f32::NAN,
            v1: 0.0,
            v2: 1.0,
        };
        assert!(nan_el.crop(&img).is_err());
    }
}

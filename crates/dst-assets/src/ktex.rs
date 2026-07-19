//! Bidirectional Klei KTEX (`.tex`) texture codec in pure cross-platform Rust.

use image::{RgbaImage, imageops::thumbnail};
use serde::{Deserialize, Serialize};
use texpresso::{Format, Params};

use crate::{BitmapFormat, Error, Result, decode_bitmap, encode_bitmap, io::take_array};

const KTEX_MAGIC: &[u8; 4] = b"KTEX";
pub(crate) const MAX_TEXTURE_DIM: u32 = 16_384;
pub(crate) const MAX_TEXTURE_PIXELS: u64 = 64 * 1024 * 1024;
const MAX_MIPMAPS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFormat {
    Dxt1,
    Dxt3,
    Dxt5,
    Rgba8,
    Rgb8,
}

impl PixelFormat {
    fn from_id(id: u32) -> Result<Self> {
        match id {
            0 => Ok(Self::Dxt1),
            1 => Ok(Self::Dxt3),
            2 => Ok(Self::Dxt5),
            4 => Ok(Self::Rgba8),
            5 => Ok(Self::Rgb8),
            other => Err(Error::unsupported(format!("KTEX pixel format {other}"))),
        }
    }

    const fn id(self) -> u32 {
        match self {
            Self::Dxt1 => 0,
            Self::Dxt3 => 1,
            Self::Dxt5 => 2,
            Self::Rgba8 => 4,
            Self::Rgb8 => 5,
        }
    }

    fn compression(self) -> Option<Format> {
        match self {
            Self::Dxt1 => Some(Format::Bc1),
            Self::Dxt3 => Some(Format::Bc2),
            Self::Dxt5 => Some(Format::Bc3),
            Self::Rgba8 | Self::Rgb8 => None,
        }
    }

    pub(crate) fn pitch(self, width: u32) -> Result<u16> {
        let bytes = match self {
            Self::Dxt1 => width.div_ceil(4) * 8,
            Self::Dxt3 | Self::Dxt5 => width.div_ceil(4) * 16,
            Self::Rgba8 => width * 4,
            Self::Rgb8 => width * 3,
        };
        u16::try_from(bytes)
            .map_err(|_| Error::limit("KTEX row pitch", u64::from(u16::MAX), u64::from(bytes)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MipmapInfo {
    pub width: u16,
    pub height: u16,
    pub pitch: u16,
    pub data_size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KtexHeader {
    pub platform: u8,
    pub pixel_format: PixelFormat,
    pub texture_type: u8,
    pub flags: u8,
    pub mipmaps: Vec<MipmapInfo>,
}

/// How premultiplied alpha stored in DST textures is handled during decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlphaMode {
    /// Convert premultiplied RGBA into standard straight-alpha RGBA (default for bitmap export).
    #[default]
    Unpremultiply,
    /// Keep raw premultiplied RGBA (required for accurate skeletal animation compositing).
    Premultiplied,
    /// Composite premultiplied pixels directly over a solid RGB backdrop.
    CompositeBackdrop([u8; 3]),
}

impl AlphaMode {
    pub fn from_backdrop(backdrop: Option<[u8; 3]>) -> Self {
        match backdrop {
            Some(rgb) => Self::CompositeBackdrop(rgb),
            None => Self::Unpremultiply,
        }
    }

    pub fn parse(mode: &str, backdrop: Option<[u8; 3]>) -> Result<Self> {
        match (mode, backdrop) {
            ("unpremultiply", bg) => Ok(Self::from_backdrop(bg)),
            ("premultiplied", None) => Ok(Self::Premultiplied),
            ("premultiplied", Some(_)) => Err(Error::invalid_format(
                "backdrop cannot be combined with premultiplied alpha",
            )),
            _ => Err(Error::invalid_format(
                "alpha must be unpremultiply or premultiplied",
            )),
        }
    }

    pub(crate) fn apply_premultiplied(self, rgba: &mut [u8]) {
        match self {
            Self::Premultiplied => {}
            Self::Unpremultiply => unpremultiply_in_place(rgba),
            Self::CompositeBackdrop(bg) => composite_backdrop_in_place(rgba, bg),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KtexDecodeOptions {
    pub mipmap: usize,
    pub alpha: AlphaMode,
    pub flip_y: bool,
}

impl Default for KtexDecodeOptions {
    fn default() -> Self {
        Self {
            mipmap: 0,
            alpha: AlphaMode::Unpremultiply,
            flip_y: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KtexEncodeOptions {
    pub format: PixelFormat,
    pub generate_mipmaps: bool,
    pub premultiply_alpha: bool,
    pub flip_y: bool,
}

impl Default for KtexEncodeOptions {
    fn default() -> Self {
        Self {
            format: PixelFormat::Dxt5,
            generate_mipmaps: true,
            premultiply_alpha: true,
            flip_y: true,
        }
    }
}

pub(crate) fn check_image(image: &RgbaImage) -> Result<()> {
    let (width, height) = image.dimensions();
    check_dimensions(width, height)?;
    if image.as_raw().len() != width as usize * height as usize * 4 {
        return Err(Error::invalid_format(
            "RGBA buffer length does not match dimensions",
        ));
    }
    Ok(())
}

pub(crate) fn check_dimensions(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::invalid_format("texture dimensions must be non-zero"));
    }
    if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
        return Err(Error::limit(
            "texture dimension",
            u64::from(MAX_TEXTURE_DIM),
            u64::from(width.max(height)),
        ));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_TEXTURE_PIXELS {
        return Err(Error::limit("texture pixels", MAX_TEXTURE_PIXELS, pixels));
    }
    Ok(())
}

/// Inspect KTEX header and mipmap table without decoding pixel payloads.
pub fn inspect_ktex(bytes: &[u8]) -> Result<KtexHeader> {
    Ok(Ktex::parse(bytes)?.header)
}

/// Decode one mipmap level of a KTEX binary buffer to RGBA8888.
pub fn decode_ktex(bytes: &[u8], opts: &KtexDecodeOptions) -> Result<RgbaImage> {
    Ktex::parse(bytes)?.decode(opts)
}

impl MipmapInfo {
    fn read(table: &mut &[u8]) -> Option<Self> {
        Some(Self {
            width: u16::from_le_bytes(take_array(table)?),
            height: u16::from_le_bytes(take_array(table)?),
            pitch: u16::from_le_bytes(take_array(table)?),
            data_size: u32::from_le_bytes(take_array(table)?),
        })
    }
}

pub(crate) struct Ktex<'a> {
    pub(crate) header: KtexHeader,
    pixels: &'a [u8],
}

impl<'a> Ktex<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Self> {
        let (spec, mut data) = bytes
            .strip_prefix(KTEX_MAGIC)
            .and_then(|data| data.split_first_chunk())
            .ok_or_else(|| Error::invalid_format("missing KTEX magic header"))?;
        let spec = u32::from_le_bytes(*spec);
        let platform = (spec & 0xF) as u8;
        let pixel_format = PixelFormat::from_id((spec >> 4) & 0x1F)?;
        let texture_type = ((spec >> 9) & 0xF) as u8;
        let num_mips = ((spec >> 13) & 0x1F) as usize;
        let flags = ((spec >> 18) & 0x3) as u8;
        if num_mips == 0 {
            return Err(Error::invalid_format("KTEX texture has zero mipmaps"));
        }
        if num_mips > MAX_MIPMAPS {
            return Err(Error::limit(
                "KTEX mipmaps",
                MAX_MIPMAPS as u64,
                num_mips as u64,
            ));
        }
        let mut mipmaps = Vec::with_capacity(num_mips);
        for _ in 0..num_mips {
            let mip = MipmapInfo::read(&mut data)
                .ok_or_else(|| Error::invalid_format("truncated KTEX mipmap table"))?;
            check_dimensions(mip.width.into(), mip.height.into())?;
            mipmaps.push(mip);
        }
        let pixels = data;
        for mip in &mipmaps {
            data.split_off(..mip.data_size as usize)
                .ok_or_else(|| Error::invalid_format("truncated KTEX pixel payload"))?;
        }
        Ok(Self {
            header: KtexHeader {
                platform,
                pixel_format,
                texture_type,
                flags,
                mipmaps,
            },
            pixels,
        })
    }

    pub(crate) fn decode(&self, opts: &KtexDecodeOptions) -> Result<RgbaImage> {
        let header = &self.header;
        let mip = header.mipmaps.get(opts.mipmap).ok_or_else(|| {
            Error::not_found(format!(
                "mipmap {} (available: 0..{})",
                opts.mipmap,
                header.mipmaps.len()
            ))
        })?;
        let offset: usize = header.mipmaps[..opts.mipmap]
            .iter()
            .map(|m| m.data_size as usize)
            .sum();
        let raw = &self.pixels[offset..offset + mip.data_size as usize];
        let (w, h) = (u32::from(mip.width), u32::from(mip.height));
        let mut rgba = if let Some(format) = header.pixel_format.compression() {
            let (width, height) = (w as usize, h as usize);
            if raw.len() < format.compressed_size(width, height) {
                return Err(Error::invalid_format("truncated BCn KTEX payload"));
            }
            let mut rgba = vec![0; width * height * 4];
            format.decompress(raw, width, height, &mut rgba);
            rgba
        } else {
            let bpp = if header.pixel_format == PixelFormat::Rgb8 {
                3
            } else {
                4
            };
            decode_raw_rows(raw, w as usize, h as usize, usize::from(mip.pitch), bpp)?
        };
        if opts.flip_y {
            flip_vertical_in_place(&mut rgba, w as usize, h as usize);
        }
        if header.pixel_format != PixelFormat::Rgb8 {
            opts.alpha.apply_premultiplied(&mut rgba);
        }
        Ok(RgbaImage::from_raw(w, h, rgba).expect("decoded KTEX dimensions"))
    }
}

fn decode_raw_rows(raw: &[u8], w: usize, h: usize, pitch: usize, bpp: usize) -> Result<Vec<u8>> {
    let row_bytes = w * bpp;
    let stride = pitch.max(row_bytes);
    if raw.len() / stride < h {
        return Err(Error::invalid_format("truncated raw KTEX payload"));
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in raw.chunks_exact(stride).take(h) {
        let pixels = &row[..row_bytes];
        if bpp == 4 {
            rgba.extend_from_slice(pixels);
        } else {
            for &[r, g, b] in pixels.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
    }
    Ok(rgba)
}

/// Decode a KTEX atlas or a top-down, straight-alpha PNG or WebP sheet.
pub fn decode_atlas_texture(bytes: &[u8], opts: &KtexDecodeOptions) -> Result<RgbaImage> {
    if bytes.starts_with(KTEX_MAGIC) {
        return decode_ktex(bytes, opts);
    }
    if opts.mipmap != 0 {
        return Err(Error::not_found("PNG and WebP atlases have only mipmap 0"));
    }
    let mut image = decode_bitmap(bytes)?;
    if opts.alpha != AlphaMode::Unpremultiply {
        premultiply_in_place(&mut image);
        if let AlphaMode::CompositeBackdrop(bg) = opts.alpha {
            composite_backdrop_in_place(&mut image, bg);
        }
    }
    Ok(image)
}

/// Export one KTEX mipmap as a lossless bitmap.
pub fn ktex_to_bitmap(
    bytes: &[u8],
    opts: &KtexDecodeOptions,
    format: BitmapFormat,
) -> Result<Vec<u8>> {
    encode_bitmap(&decode_ktex(bytes, opts)?, format)
}

/// Encode a PNG or WebP image as a Klei texture.
pub fn bitmap_to_ktex(bytes: &[u8], opts: &KtexEncodeOptions) -> Result<Vec<u8>> {
    encode_ktex(decode_bitmap(bytes)?, opts)
}

/// Encode top-down straight-alpha RGBA8888 image into Klei KTEX binary format.
pub(crate) fn encode_ktex(mut image: RgbaImage, opts: &KtexEncodeOptions) -> Result<Vec<u8>> {
    check_image(&image)?;
    let has_alpha = opts.format != PixelFormat::Rgb8;
    let straight = has_alpha && (opts.format == PixelFormat::Dxt1 || !opts.premultiply_alpha);
    if has_alpha && !straight {
        premultiply_in_place(&mut image);
    }
    let mut levels = Vec::new();
    loop {
        let (w, h) = image.dimensions();
        let more = opts.generate_mipmaps && (w > 1 || h > 1) && levels.len() + 1 < MAX_MIPMAPS;
        // Filter top-down, in premultiplied space, before preparing the current level for storage.
        let next = more.then(|| {
            let mut base;
            let source = if straight && levels.is_empty() {
                base = image.clone();
                premultiply_in_place(&mut base);
                &base
            } else {
                &image
            };
            thumbnail(source, (w / 2).max(1), (h / 2).max(1))
        });
        if straight && !levels.is_empty() {
            unpremultiply_in_place(&mut image);
        }
        if opts.flip_y {
            flip_vertical_in_place(&mut image, w as usize, h as usize);
        }
        let encoded = if let Some(format) = opts.format.compression() {
            let (width, height) = (w as usize, h as usize);
            let mut encoded = vec![0; format.compressed_size(width, height)];
            // Preserve contrasting edge colors even when most of a block is transparent.
            let params = Params {
                algorithm: texpresso::Algorithm::IterativeClusterFit,
                weigh_colour_by_alpha: true,
                ..Params::default()
            };
            format.compress(&image, width, height, params, &mut encoded);
            encoded
        } else if opts.format == PixelFormat::Rgb8 {
            let mut rgb = Vec::with_capacity((w * h * 3) as usize);
            for px in image.as_chunks::<4>().0 {
                rgb.extend_from_slice(&px[..3]);
            }
            rgb
        } else {
            image.into_raw()
        };
        levels.push((
            MipmapInfo {
                width: w as u16,
                height: h as u16,
                pitch: opts.format.pitch(w)?,
                data_size: encoded.len() as u32,
            },
            encoded,
        ));
        let Some(next) = next else { break };
        image = next;
    }

    let num_mips = levels.len() as u32;
    // Platform 0 (PC/Generic), texture_type 1 (2D), flags 3, remainder 0xFFF (post-caves DST).
    let spec: u32 =
        (opts.format.id() << 4) | (1u32 << 9) | (num_mips << 13) | (3u32 << 18) | (0xFFFu32 << 20);
    let payload_bytes: usize = levels.iter().map(|(_, data)| data.len()).sum();
    let mut out = Vec::with_capacity(8 + levels.len() * 10 + payload_bytes);
    out.extend_from_slice(KTEX_MAGIC);
    out.extend_from_slice(&spec.to_le_bytes());
    for (mip, _) in &levels {
        out.extend_from_slice(&mip.width.to_le_bytes());
        out.extend_from_slice(&mip.height.to_le_bytes());
        out.extend_from_slice(&mip.pitch.to_le_bytes());
        out.extend_from_slice(&mip.data_size.to_le_bytes());
    }
    for (_, data) in levels {
        out.extend_from_slice(&data);
    }
    Ok(out)
}

fn flip_vertical_in_place(rgba: &mut [u8], width: usize, height: usize) {
    let row_bytes = width * 4;
    for y in 0..(height / 2) {
        let top = y * row_bytes;
        let bottom = (height - 1 - y) * row_bytes;
        let (first, second) = rgba.split_at_mut(bottom);
        first[top..top + row_bytes].swap_with_slice(&mut second[..row_bytes]);
    }
}

pub(crate) fn premultiply_in_place(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = u16::from(px[3]);
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            px[0] = ((u16::from(px[0]) * a + 127) / 255) as u8;
            px[1] = ((u16::from(px[1]) * a + 127) / 255) as u8;
            px[2] = ((u16::from(px[2]) * a + 127) / 255) as u8;
        }
    }
}

pub(crate) fn unpremultiply_in_place(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            // Clamp to 255 because BC3 quantization can produce RGB slightly > A.
            px[0] = ((u32::from(px[0]) * 255 + a / 2) / a).min(255) as u8;
            px[1] = ((u32::from(px[1]) * 255 + a / 2) / a).min(255) as u8;
            px[2] = ((u32::from(px[2]) * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

fn composite_backdrop_in_place(rgba: &mut [u8], bg: [u8; 3]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        // Block compression can leave color in fully transparent pixels.
        let alpha = px[3];
        for (channel, bg) in px[..3].iter_mut().zip(bg) {
            let behind = (u16::from(bg) * u16::from(255 - alpha) + 127) / 255;
            *channel = (*channel).min(alpha) + behind as u8;
        }
        px[3] = 255;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asymmetric_image(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| {
            if x == 0 && y == 0 {
                return image::Rgba([0; 4]);
            }
            image::Rgba([
                (x * 255 / w) as u8,
                if y < h / 2 { 220 } else { 30 },
                (y * 255 / h) as u8,
                if y == h - 1 { 128 } else { 255 },
            ])
        })
    }

    #[test]
    fn bitmap_requires_exactly_one_rgba_pixel_per_position() {
        let extra = RgbaImage::from_raw(1, 1, vec![0; 8]).unwrap();
        for format in [BitmapFormat::Png, BitmapFormat::WebP] {
            assert!(encode_bitmap(&RgbaImage::new(0, 1), format).is_err());
            assert!(encode_bitmap(&extra, format).is_err());
        }
    }

    #[test]
    fn bitmap_conversions_preserve_pixels_and_orientation() {
        let image = RgbaImage::from_raw(1, 2, vec![255, 0, 0, 128, 0, 20, 50, 255]).unwrap();
        let opts = KtexEncodeOptions {
            format: PixelFormat::Rgba8,
            ..Default::default()
        };
        for (format, expected) in [
            (BitmapFormat::Png, image::ImageFormat::Png),
            (BitmapFormat::WebP, image::ImageFormat::WebP),
        ] {
            let input = encode_bitmap(&image, format).unwrap();
            let tex = bitmap_to_ktex(&input, &opts).unwrap();
            let output = ktex_to_bitmap(&tex, &KtexDecodeOptions::default(), format).unwrap();
            assert_eq!(image::guess_format(&output).unwrap(), expected);
            assert_eq!(decode_bitmap(&output).unwrap(), image);
        }
    }

    #[test]
    fn bitmap_atlases_keep_top_down_rows_and_apply_alpha_at_mipmap_zero() {
        let src = RgbaImage::from_raw(1, 2, vec![255, 0, 0, 128, 0, 0, 0, 0]).unwrap();
        for format in [BitmapFormat::Png, BitmapFormat::WebP] {
            let sheet = encode_bitmap(&src, format).unwrap();
            let decode = |alpha, mipmap| {
                decode_atlas_texture(
                    &sheet,
                    &KtexDecodeOptions {
                        alpha,
                        mipmap,
                        flip_y: true,
                    },
                )
            };
            let raw = decode(AlphaMode::Premultiplied, 0).unwrap();
            assert_eq!(raw.get_pixel(0, 0).0, [128, 0, 0, 128]);
            let flat = decode(AlphaMode::CompositeBackdrop([0, 0, 255]), 0).unwrap();
            assert_eq!(flat.get_pixel(0, 0).0, [128, 0, 127, 255]);
            assert_eq!(flat.get_pixel(0, 1).0, [0, 0, 255, 255]);
            assert!(matches!(
                decode(AlphaMode::Unpremultiply, 1),
                Err(Error::NotFound(_))
            ));
        }
    }

    #[test]
    fn roundtrip_rgba8_preserves_orientation_and_pixels() {
        let src = asymmetric_image(13, 9);
        let ktex = encode_ktex(
            src.clone(),
            &KtexEncodeOptions {
                format: PixelFormat::Rgba8,
                generate_mipmaps: true,
                premultiply_alpha: true,
                flip_y: true,
            },
        )
        .unwrap();
        let header = inspect_ktex(&ktex).unwrap();
        assert_eq!(header.pixel_format, PixelFormat::Rgba8);
        assert_eq!(header.mipmaps.first().unwrap().width, 13);
        assert_eq!(header.mipmaps.last().unwrap().width, 1);
        assert_eq!(header.mipmaps.last().unwrap().height, 1);

        let decoded = decode_ktex(&ktex, &KtexDecodeOptions::default()).unwrap();
        assert_eq!(decoded.dimensions(), src.dimensions());
        for (a, b) in src.pixels().zip(decoded.pixels()) {
            assert_eq!(a[3], b[3]);
            if a[3] == 255 {
                assert_eq!(a, b);
            } else if a[3] > 0 {
                for ch in 0..3 {
                    assert!(a[ch].abs_diff(b[ch]) <= 2);
                }
            }
        }
    }

    #[test]
    fn roundtrip_dxt5_has_high_psnr_and_exact_endpoints() {
        let src = asymmetric_image(32, 32);
        let ktex = encode_ktex(src.clone(), &KtexEncodeOptions::default()).unwrap();
        let header = inspect_ktex(&ktex).unwrap();
        assert_eq!(header.pixel_format, PixelFormat::Dxt5);
        assert_eq!(header.mipmaps.len(), 6);
        let spec = u32::from_le_bytes(ktex[4..8].try_into().unwrap());
        assert_eq!(spec >> 20, 0xFFF);

        let decoded = decode_ktex(&ktex, &KtexDecodeOptions::default()).unwrap();
        let mse: f64 = src
            .iter()
            .zip(decoded.iter())
            .map(|(&a, &b)| {
                let d = f64::from(a) - f64::from(b);
                d * d
            })
            .sum::<f64>()
            / src.len() as f64;
        let psnr = 10.0 * (255.0_f64 * 255.0 / mse.max(1e-9)).log10();
        assert!(psnr > 32.0, "unexpectedly low DXT5 PSNR: {psnr:.2} dB");
    }

    #[test]
    fn compressed_sprites_keep_distinct_colors_and_transparent_edges() {
        let mut src = RgbaImage::new(4, 4);
        src.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        src.put_pixel(1, 0, image::Rgba([0, 255, 0, 255]));
        for format in [PixelFormat::Dxt1, PixelFormat::Dxt3, PixelFormat::Dxt5] {
            let tex = encode_ktex(
                src.clone(),
                &KtexEncodeOptions {
                    format,
                    ..Default::default()
                },
            )
            .unwrap();
            let img = decode_ktex(
                &tex,
                &KtexDecodeOptions {
                    alpha: AlphaMode::CompositeBackdrop([10, 20, 30]),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(
                img.get_pixel(0, 0)[0] > 220 && img.get_pixel(1, 0)[1] > 220,
                "{format:?}"
            );
            assert_eq!(img.get_pixel(2, 0).0, [10, 20, 30, 255]);
        }
    }

    #[test]
    fn odd_width_mipmap_includes_the_last_column() {
        let mut src = RgbaImage::new(3, 1);
        src.put_pixel(2, 0, image::Rgba([255, 0, 0, 255]));
        let tex = encode_ktex(
            src,
            &KtexEncodeOptions {
                format: PixelFormat::Rgba8,
                ..Default::default()
            },
        )
        .unwrap();
        let mip = decode_ktex(
            &tex,
            &KtexDecodeOptions {
                mipmap: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(mip.get_pixel(0, 0).0, [255, 0, 0, 85]);
    }

    #[test]
    fn transparent_blue_does_not_tint_red_mipmaps() {
        let image = RgbaImage::from_fn(2, 2, |x, _| {
            image::Rgba(if x == 0 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 0]
            })
        });
        for (format, premultiply_alpha, expected) in [
            (PixelFormat::Dxt1, true, [255, 0, 0, 255]),
            (PixelFormat::Rgba8, true, [128, 0, 0, 128]),
            (PixelFormat::Rgba8, false, [255, 0, 0, 128]),
            (PixelFormat::Rgb8, true, [128, 0, 128, 255]),
        ] {
            let bytes = encode_ktex(
                image.clone(),
                &KtexEncodeOptions {
                    format,
                    premultiply_alpha,
                    ..Default::default()
                },
            )
            .unwrap();
            let decode = |mipmap| {
                decode_ktex(
                    &bytes,
                    &KtexDecodeOptions {
                        mipmap,
                        alpha: AlphaMode::Premultiplied,
                        ..Default::default()
                    },
                )
                .unwrap()
            };
            assert_eq!(decode(1).get_pixel(0, 0).0, expected, "{format:?}");
            if !premultiply_alpha {
                assert_eq!(decode(0), image);
            }
        }
    }

    #[test]
    fn mipmap_sampling_is_independent_of_storage_orientation() {
        let mip = |flip_y| {
            let bytes = encode_ktex(
                asymmetric_image(3, 5),
                &KtexEncodeOptions {
                    format: PixelFormat::Rgba8,
                    flip_y,
                    ..Default::default()
                },
            )
            .unwrap();
            decode_ktex(
                &bytes,
                &KtexDecodeOptions {
                    mipmap: 1,
                    flip_y,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        assert_eq!(mip(true), mip(false));
    }

    #[test]
    fn unpremultiply_clamps_bc3_overshoot() {
        let mut px = [60u8, 45, 50, 40];
        unpremultiply_in_place(&mut px);
        assert_eq!(px, [255, 255, 255, 40]);
    }

    #[test]
    fn roundtrips_all_five_pixel_formats() {
        let src = asymmetric_image(16, 16);
        for fmt in [
            PixelFormat::Rgba8,
            PixelFormat::Rgb8,
            PixelFormat::Dxt1,
            PixelFormat::Dxt3,
            PixelFormat::Dxt5,
        ] {
            let ktex = encode_ktex(
                src.clone(),
                &KtexEncodeOptions {
                    format: fmt,
                    ..KtexEncodeOptions::default()
                },
            )
            .unwrap();
            assert_eq!(inspect_ktex(&ktex).unwrap().pixel_format, fmt);
            let dec = decode_ktex(&ktex, &KtexDecodeOptions::default()).unwrap();
            assert_eq!(dec.dimensions(), (16, 16));
        }
    }

    #[test]
    fn rejects_malformed_ktex() {
        assert!(inspect_ktex(b"NOPE1234").is_err());
        let mut zero_mips = Vec::from(*KTEX_MAGIC);
        zero_mips.extend_from_slice(&((2u32 << 4) | (0xFFFu32 << 20)).to_le_bytes());
        assert!(inspect_ktex(&zero_mips).is_err());

        // A complete mipmap record can declare too few bytes for its BC3 block.
        let mut short = b"KTEX".to_vec();
        short.extend_from_slice(&((2u32 << 4) | (1u32 << 13)).to_le_bytes());
        short.extend_from_slice(&[4, 0, 4, 0, 16, 0, 1, 0, 0, 0, 0]);
        assert!(decode_ktex(&short, &KtexDecodeOptions::default()).is_err());
    }
}

//! Lossless bitmaps and canvas placement shared by sprites and animated poses.
use std::{io::Cursor, path::Path, str::FromStr};

use image::{
    DynamicImage, GenericImage, ImageDecoder, Limits, Rgba, RgbaImage,
    codecs::{png::PngDecoder, webp::WebPDecoder},
    imageops::{self, FilterType},
};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, ktex};

mod animation;
pub(crate) use animation::encode_animation;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BitmapFormat {
    #[default]
    Png,
    WebP,
}

/// Output format for `AssetStore::render_with` and `AnimSet::render`.
///
/// PNG and WebP are lossless (stills or animations). GIF is animation-only (`Frame::All`),
/// quantized to 256 colors with 1-bit transparency — strictly for IM compatibility.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenderFormat {
    #[default]
    Png,
    WebP,
    Gif,
}

impl RenderFormat {
    pub(crate) fn into_still_bitmap(self) -> Result<BitmapFormat> {
        match self {
            Self::Png => Ok(BitmapFormat::Png),
            Self::WebP => Ok(BitmapFormat::WebP),
            Self::Gif => Err(Error::invalid_format(
                "GIF output requires an animation (frame = \"all\")",
            )),
        }
    }
}

impl From<BitmapFormat> for RenderFormat {
    fn from(format: BitmapFormat) -> Self {
        match format {
            BitmapFormat::Png => Self::Png,
            BitmapFormat::WebP => Self::WebP,
        }
    }
}

impl BitmapFormat {
    pub fn from_path(path: &Path) -> Result<Self> {
        match path.extension().and_then(|ext| ext.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("png") => Ok(Self::Png),
            Some(ext) if ext.eq_ignore_ascii_case("webp") => Ok(Self::WebP),
            _ => Err(Error::invalid_format(
                "bitmap output must end in .png or .webp",
            )),
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::WebP => "webp",
        }
    }
}

pub fn encode_bitmap(image: &RgbaImage, format: BitmapFormat) -> Result<Vec<u8>> {
    ktex::check_image(image)?;
    let mut out = Vec::new();
    let codec = match format {
        BitmapFormat::Png => image::ImageFormat::Png,
        BitmapFormat::WebP => image::ImageFormat::WebP,
    };
    image
        .write_to(&mut Cursor::new(&mut out), codec)
        .map_err(image_error)?;
    Ok(out)
}

fn image_error(e: image::ImageError) -> Error {
    Error::invalid_format(format!("bitmap: {e}"))
}

// Texture and atlas inputs must not silently lose an animation's remaining frames.
fn decoder(data: &[u8]) -> Result<Box<dyn ImageDecoder + '_>> {
    let cursor = Cursor::new(data);
    let decoder: Box<dyn ImageDecoder> = match image::guess_format(data) {
        Ok(image::ImageFormat::Png) => {
            let png = PngDecoder::with_limits(cursor, Limits::default()).map_err(image_error)?;
            if png.is_apng().map_err(image_error)? {
                return Err(Error::invalid_format("expected a static bitmap, got APNG"));
            }
            Box::new(png)
        }
        Ok(image::ImageFormat::WebP) => {
            let webp = WebPDecoder::new(cursor).map_err(image_error)?;
            if webp.has_animation() {
                return Err(Error::invalid_format(
                    "expected a static bitmap, got animated WebP",
                ));
            }
            Box::new(webp)
        }
        _ => return Err(Error::invalid_format("expected a PNG or WebP bitmap")),
    };
    let (width, height) = decoder.dimensions();
    ktex::check_dimensions(width, height)?;
    Ok(decoder)
}

pub(crate) fn bitmap_dimensions(data: &[u8]) -> Result<(u32, u32)> {
    Ok(decoder(data)?.dimensions())
}

pub fn decode_bitmap(data: &[u8]) -> Result<RgbaImage> {
    DynamicImage::from_decoder(decoder(data)?)
        .map(DynamicImage::into_rgba8)
        .map_err(image_error)
}

/// Canvas sizes are in pixels. A larger canvas adds margins without enlarging the artwork.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    rename_all = "lowercase",
    expecting = "\"native\", \"auto\" or a (width, height) pair"
)]
pub enum Canvas {
    #[default]
    Native,
    Auto,
    #[serde(untagged)]
    Fixed(u32, u32),
}

impl FromStr for Canvas {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "native" => Ok(Self::Native),
            "auto" => Ok(Self::Auto),
            _ => {
                let (w, h) = s
                    .split_once('x')
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .ok_or_else(|| {
                        Error::invalid_format("canvas must be native, auto or WIDTHxHEIGHT")
                    })?;
                ktex::check_dimensions(w, h)?;
                Ok(Self::Fixed(w, h))
            }
        }
    }
}

pub(crate) struct Layout {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub x: u32,
    pub y: u32,
}

impl Canvas {
    pub(crate) fn layout(self, w: u32, h: u32) -> Result<Layout> {
        let (width, height) = match self {
            Canvas::Native => (w, h),
            Canvas::Auto => {
                let side = w.max(h).clamp(512, 2048).next_power_of_two();
                (side, side)
            }
            Canvas::Fixed(width, height) => (width, height),
        };
        ktex::check_dimensions(width, height)?;
        let scale = (width as f32 / w as f32)
            .min(height as f32 / h as f32)
            .min(1.0);
        // Integer placement avoids resampling a native image for odd margins.
        let margin = |canvas: u32, source: u32| {
            canvas.saturating_sub((source as f32 * scale).round() as u32) / 2
        };
        Ok(Layout {
            width,
            height,
            scale,
            x: margin(width, w),
            y: margin(height, h),
        })
    }

    pub(crate) fn place(
        self,
        mut image: RgbaImage,
        backdrop: Option<[u8; 3]>,
    ) -> Result<RgbaImage> {
        let (w, h) = image.dimensions();
        let Layout {
            width,
            height,
            scale,
            x,
            y,
        } = self.layout(w, h)?;
        if (width, height) == (w, h) {
            return Ok(image);
        }
        if scale < 1.0 {
            let target = |source: u32| ((source as f32 * scale).round() as u32).max(1);
            ktex::premultiply_in_place(&mut image);
            image = imageops::resize(&image, target(w), target(h), FilterType::Triangle);
            ktex::unpremultiply_in_place(&mut image);
        }
        let bg = backdrop.map_or([0; 4], |[r, g, b]| [r, g, b, 255]);
        let mut out = RgbaImage::from_pixel(width, height, Rgba(bg));
        out.copy_from(&image, x, y).map_err(image_error)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_lossless_codecs_preserve_rgba_including_transparent_pixels() {
        let pixels =
            RgbaImage::from_raw(3, 1, vec![10, 20, 30, 0, 120, 10, 180, 127, 1, 2, 3, 255])
                .unwrap();
        for format in [BitmapFormat::Png, BitmapFormat::WebP] {
            assert_eq!(
                decode_bitmap(&encode_bitmap(&pixels, format).unwrap()).unwrap(),
                pixels
            );
        }
    }

    #[test]
    fn canvas_centres_without_upscaling_and_fits_oversized_content() {
        let image = RgbaImage::from_pixel(256, 16, Rgba([10, 20, 30, 255]));
        let padded = Canvas::Auto.place(image.clone(), None).unwrap();
        assert_eq!(padded.dimensions(), (512, 512));
        assert_eq!(padded.get_pixel(128, 248), image.get_pixel(0, 0));
        assert_eq!(padded.pixels().filter(|p| p[3] > 0).count(), 256 * 16);
        let fixed = Canvas::Fixed(128, 64).place(image, None).unwrap();
        assert_eq!(fixed.dimensions(), (128, 64));
        assert_eq!(fixed.pixels().filter(|p| p[3] > 0).count(), 128 * 8);
        let medium = Canvas::Auto.layout(317, 609).unwrap();
        assert_eq!(
            (medium.width, medium.height, medium.scale),
            (1024, 1024, 1.0)
        );
        let large = Canvas::Auto.layout(4096, 1024).unwrap();
        assert_eq!(
            (large.width, large.height, large.scale, large.y),
            (2048, 2048, 0.5, 768)
        );
    }
}

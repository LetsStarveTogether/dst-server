use std::io::{BufRead, Cursor, Seek};

use anyhow::{Context, Result, ensure};
use image::RgbImage;
use image_webp::{ColorType, WebPDecoder, WebPEncoder};
use serde::{Deserialize, Serialize};

use crate::MapOrigin;

const DESCRIPTION: &str = "Description";
const MAX_XMP_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Game {
    #[serde(rename = "Don't Starve Together")]
    Dst,
}

/// PNG, WebP and SVG previews carry the same JSON description.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImageOrigin {
    game: Game,
    #[serde(flatten)]
    pub origin: MapOrigin,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview_patch: bool,
}

impl ImageOrigin {
    pub(super) fn describe(origin: &MapOrigin, preview_patch: bool) -> Result<String> {
        Ok(serde_json::to_string(&Self {
            game: Game::Dst,
            origin: origin.clone(),
            preview_patch,
        })?)
    }

    /// Read the description directly from an exported image without rendering its pixels.
    pub fn read(bytes: &[u8]) -> Result<Self> {
        Self::from_reader(Cursor::new(bytes))
    }

    /// Read the metadata of an original file without decoding its pixels.
    pub fn from_reader(mut reader: impl BufRead + Seek) -> Result<Self> {
        let mut signature = [0; 8];
        reader.read_exact(&mut signature)?;
        reader.rewind()?;
        let description = if &signature == b"\x89PNG\r\n\x1a\n" {
            let reader = png::Decoder::new(reader).read_info()?;
            let mut chunk = reader
                .info()
                .utf8_text
                .iter()
                .find(|chunk| chunk.keyword == DESCRIPTION)
                .context("PNG has no map description")?
                .clone();
            chunk.decompress_text()?;
            chunk.get_text()?
        } else if signature.starts_with(b"RIFF") {
            let mut decoder = WebPDecoder::new(reader)?;
            decoder.set_memory_limit(MAX_XMP_BYTES);
            let xmp = decoder
                .xmp_metadata()?
                .context("WebP has no map description")?;
            super::metadata::xmp_description(&xmp)?
        } else {
            super::metadata::description(reader.take(crate::MAX_SAVE_BYTES as u64))?
        };
        serde_json::from_str(&description).context("invalid DST map description")
    }
}

pub(super) fn png_image(image: &RgbImage, description: String) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, image.width(), image.height());
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.add_itxt_chunk(DESCRIPTION.into(), description)?;
    let mut writer = encoder.write_header()?;
    writer.write_image_data(image)?;
    writer.finish()?;
    Ok(bytes)
}

pub(super) fn webp_image(image: &RgbImage, description: String) -> Result<Vec<u8>> {
    let xmp = super::metadata::xmp(&description);
    ensure!(
        xmp.len() <= MAX_XMP_BYTES,
        "WebP map metadata exceeds 1 MiB"
    );
    let mut bytes = Vec::new();
    let mut encoder = WebPEncoder::new(&mut bytes);
    encoder.set_xmp_metadata(xmp);
    encoder.encode(image, image.width(), image.height(), ColorType::Rgb8)?;
    Ok(bytes)
}

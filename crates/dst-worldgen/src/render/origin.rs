use std::{
    fmt::Write,
    io::{BufRead, Cursor, Seek},
};

use anyhow::{Context, Result, bail, ensure};
use exif::{Field, In, Tag, Value, experimental::Writer};
use image::{ExtendedColorType, ImageEncoder, RgbImage, codecs::jpeg::JpegEncoder};
use serde::{Deserialize, Serialize};

use crate::MapOrigin;

const DESCRIPTION: &str = "Description";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Game {
    #[serde(rename = "Don't Starve Together")]
    Dst,
}

/// The same JSON description travels in PNG, JPEG and SVG original files.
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

    /// Read the metadata at the start of an original file without loading the image.
    pub fn from_reader(mut reader: impl BufRead + Seek) -> Result<Self> {
        let mut signature = [0; 8];
        reader.read_exact(&mut signature)?;
        reader.rewind()?;
        let description = if &signature == b"\x89PNG\r\n\x1a\n" {
            let reader = png::Decoder::new(reader).read_info()?;
            reader
                .info()
                .utf8_text
                .iter()
                .find(|chunk| chunk.keyword == DESCRIPTION)
                .context("PNG has no map description")?
                .get_text()?
        } else if signature.starts_with(b"\xff\xd8") {
            let exif = exif::Reader::new().read_from_container(&mut reader)?;
            let field = exif
                .get_field(Tag::ImageDescription, In::PRIMARY)
                .context("JPEG has no map description")?;
            let Value::Ascii(parts) = &field.value else {
                bail!("invalid JPEG ImageDescription")
            };
            std::str::from_utf8(parts.first().context("empty JPEG ImageDescription")?)?.to_owned()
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
    encoder.set_filter(png::Filter::Adaptive);
    encoder.add_itxt_chunk(DESCRIPTION.into(), description)?;
    let mut writer = encoder.write_header()?;
    writer.write_image_data(image)?;
    writer.finish()?;
    Ok(bytes)
}

pub(super) fn jpeg_image(image: &RgbImage, description: &str) -> Result<Vec<u8>> {
    // Exif ImageDescription uses ASCII. JSON escapes preserve arbitrary shard names and seeds.
    let mut ascii = String::with_capacity(description.len());
    for c in description.chars() {
        if c.is_ascii() {
            ascii.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(ascii, "\\u{unit:04x}")?;
            }
        }
    }
    let field = Field {
        tag: Tag::ImageDescription,
        ifd_num: In::PRIMARY,
        value: Value::Ascii(vec![ascii.into_bytes()]),
    };
    let mut writer = Writer::new();
    writer.push_field(&field);
    let mut tiff = Cursor::new(Vec::new());
    writer.write(&mut tiff, false)?;
    // The APP1 length includes its two length bytes and the six-byte Exif signature.
    ensure!(
        tiff.get_ref().len() <= usize::from(u16::MAX) - 8,
        "map description exceeds the JPEG APP1 limit"
    );
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 90);
    encoder.set_exif_metadata(tiff.into_inner())?;
    encoder.encode(
        image,
        image.width(),
        image.height(),
        ExtendedColorType::Rgb8,
    )?;
    Ok(bytes)
}

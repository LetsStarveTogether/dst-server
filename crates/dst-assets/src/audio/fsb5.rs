//! Pure-Rust FSB5 (FMOD Sound Bank v5) container parser.
//!
//! Covers all codecs present in Don't Starve Together (`PCM16`, `MPEG`/MP3, and `Vorbis`),
//! including FMOD's 4-byte-aligned MPEG framing and filename sanitization/disambiguation.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{
    Error, Result,
    io::{MAX_ENTRY_BYTES, WINDOWS_RESERVED, take_array, validate_relative_path},
};

use super::{AudioFormat, SAMPLE_RATES};

pub const MAX_FSB_BYTES: u64 = MAX_ENTRY_BYTES;
pub const MAX_FSB_SUBSOUNDS: usize = 65_536;
const MAX_FSB_CHUNKS_PER_SUBSOUND: usize = 32;
const MAX_SUBSOUND_NAME_BYTES: usize = 1_024;
const FSB5_HEADER_SIZE: usize = 60;

/// FMOD5 sample-rate index table (`0..=10`), matching vgmstream's `fsb5.c`.
const FSB5_SAMPLE_RATES: [u32; 11] = [
    4_000, 8_000, 11_000, 11_025, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 96_000,
];

/// Audio codec stored inside an FSB5 sound bank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    Pcm16,
    Mpeg,
    Vorbis,
}

impl AudioCodec {
    fn from_fsb5_mode(mode: u32) -> Result<Self> {
        match mode {
            2 => Ok(Self::Pcm16),
            11 => Ok(Self::Mpeg),
            15 => Ok(Self::Vorbis),
            other => Err(Error::unsupported(format!(
                "unsupported FSB5 audio codec mode {other} ({})",
                mode_name(other)
            ))),
        }
    }
}

fn mode_name(mode: u32) -> &'static str {
    match mode {
        1 => "pcm8",
        2 => "pcm16",
        3 => "pcm24",
        4 => "pcm32",
        5 => "pcm_float",
        6 => "gcadpcm",
        7 => "imaadpcm",
        8 => "vag",
        9 => "hevag",
        10 => "xma",
        11 => "mpeg",
        12 => "celt",
        13 => "at9",
        14 => "xwma",
        15 => "vorbis",
        16 => "fadpcm",
        17 => "opus",
        _ => "unknown",
    }
}

/// Metadata for a single subsound entry inside an FSB5 bank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsoundInfo {
    pub index: usize,
    pub name: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: u32,
    pub duration_ms: u64,
    pub data_offset: u64,
    /// Encoded bytes in the bank, excluding alignment padding for PCM16.
    pub data_size: u64,
    #[serde(default)]
    pub loop_range: Option<(u32, u32)>,
    #[serde(default)]
    pub vorbis_crc32: Option<u32>,
}

/// Header and subsound directory parsed from an FSB5 bank without decoding audio payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsbInfo {
    pub version: u32,
    pub codec: AudioCodec,
    pub subsounds: Vec<SubsoundInfo>,
}

pub(crate) struct ParsedFsb {
    pub info: FsbInfo,
    pub data_start: usize,
}

pub(crate) fn parse_fsb5(data: &[u8]) -> Result<ParsedFsb> {
    if data.len() as u64 > MAX_FSB_BYTES {
        return Err(Error::limit("fsb bank", MAX_FSB_BYTES, data.len() as u64));
    }
    let header = data
        .first_chunk::<FSB5_HEADER_SIZE>()
        .filter(|h| h.starts_with(b"FSB5"))
        .ok_or_else(|| Error::invalid_format("expected an FSB5 sound bank"))?;
    let words = header.as_chunks::<4>().0;
    let field = |i: usize| u32::from_le_bytes(words[i]);
    let version = field(1);
    if version != 1 {
        return Err(Error::unsupported(format!(
            "unsupported FSB5 version {version} (expected 1)"
        )));
    }
    let num_samples = field(2) as usize;
    let shdr_size = field(3) as usize;
    let name_size = field(4) as usize;
    let data_size = field(5) as usize;
    let codec = AudioCodec::from_fsb5_mode(field(6))?;

    if num_samples > MAX_FSB_SUBSOUNDS {
        return Err(Error::limit(
            "fsb subsounds",
            MAX_FSB_SUBSOUNDS as u64,
            num_samples as u64,
        ));
    }

    let shdr_start = FSB5_HEADER_SIZE;
    let name_start = shdr_start
        .checked_add(shdr_size)
        .ok_or_else(|| Error::invalid_format("FSB5 header size overflow"))?;
    let data_start = name_start
        .checked_add(name_size)
        .ok_or_else(|| Error::invalid_format("FSB5 name table overflow"))?;
    let data_end = data_start
        .checked_add(data_size)
        .ok_or_else(|| Error::invalid_format("FSB5 payload size overflow"))?;
    if data_end > data.len() {
        return Err(Error::invalid_format(format!(
            "truncated FSB5 bank: declared {data_end} bytes, found {}",
            data.len()
        )));
    }

    let mut headers = &data[shdr_start..name_start];
    let mut subsounds = Vec::with_capacity(num_samples.min(headers.len() / 8));
    for index in 0..num_samples {
        let hdr = u64::from_le_bytes(take_array(&mut headers).ok_or_else(|| {
            Error::invalid_format(format!("truncated FSB5 subsound header at index {index}"))
        })?);

        let mut has_next = (hdr & 1) != 0;
        let freq_idx = ((hdr >> 1) & 0xF) as usize;
        let mut channels = match (hdr >> 5) & 0x3 {
            0 => 1,
            1 => 2,
            2 => 6,
            3 => 8,
            _ => unreachable!(),
        };
        let data_offset = ((hdr >> 7) & 0x07FF_FFFF) * 32;
        let samples = ((hdr >> 34) & 0x3FFF_FFFF) as u32;
        let mut sample_rate = FSB5_SAMPLE_RATES.get(freq_idx).copied().unwrap_or(0);
        let mut loop_range = None;
        let mut vorbis_crc32 = None;

        let mut chunks_seen = 0usize;
        while has_next {
            chunks_seen += 1;
            if chunks_seen > MAX_FSB_CHUNKS_PER_SUBSOUND {
                return Err(Error::limit(
                    "fsb subsound chunks",
                    MAX_FSB_CHUNKS_PER_SUBSOUND as u64,
                    chunks_seen as u64,
                ));
            }
            let chdr = u32::from_le_bytes(take_array(&mut headers).ok_or_else(|| {
                Error::invalid_format(format!("truncated FSB5 chunk header at subsound {index}"))
            })?);
            has_next = (chdr & 1) != 0;
            let chunk_size = ((chdr >> 1) & 0x00FF_FFFF) as usize;
            let chunk_type = (chdr >> 25) & 0x7F;
            let mut chunk = headers.split_off(..chunk_size).ok_or_else(|| {
                Error::invalid_format(format!("truncated FSB5 chunk payload at subsound {index}"))
            })?;
            let mut field = |kind: &str| {
                take_array(&mut chunk)
                    .map(u32::from_le_bytes)
                    .ok_or_else(|| Error::invalid_format(format!("truncated FSB5 {kind} chunk")))
            };
            match chunk_type {
                1 => {
                    channels = u16::from(
                        *chunk
                            .first()
                            .ok_or_else(|| Error::invalid_format("empty FSB5 CHANNELS chunk"))?,
                    );
                }
                2 => sample_rate = field("FREQUENCY")?,
                3 => loop_range = Some((field("LOOP")?, field("LOOP")?)),
                11 => vorbis_crc32 = Some(field("VORBISDATA")?),
                _ => {}
            }
        }

        if !SAMPLE_RATES.contains(&sample_rate) {
            return Err(Error::invalid_format(format!(
                "invalid FSB5 sample rate {sample_rate} Hz at subsound {index}"
            )));
        }
        if !matches!(channels, 1 | 2) {
            return Err(Error::unsupported(format!(
                "unsupported channel count {channels} at subsound {index} (only mono/stereo supported)"
            )));
        }
        if codec == AudioCodec::Vorbis && vorbis_crc32.is_none() {
            return Err(Error::invalid_format(format!(
                "FSB5 Vorbis subsound {index} is missing its VORBISDATA setup CRC"
            )));
        }
        if data_offset > data_size as u64 {
            return Err(Error::invalid_format(format!(
                "FSB5 subsound {index} data offset {data_offset} exceeds payload size {data_size}"
            )));
        }

        subsounds.push(SubsoundInfo {
            index,
            name: None,
            sample_rate,
            channels,
            samples,
            duration_ms: u64::from(samples) * 1_000 / u64::from(sample_rate),
            data_offset,
            data_size: 0,
            loop_range,
            vorbis_crc32,
        });
    }

    parse_name_table(&data[name_start..data_start], &mut subsounds)?;
    for index in 0..num_samples {
        let next_offset = subsounds
            .get(index + 1)
            .map_or(data_size as u64, |next| next.data_offset);
        let sub = &mut subsounds[index];
        sub.data_size = next_offset.checked_sub(sub.data_offset).ok_or_else(|| {
            Error::invalid_format(format!(
                "non-monotonic FSB5 subsound offset at index {index}"
            ))
        })?;
        if codec == AudioCodec::Pcm16 {
            let frame_size = u64::from(sub.channels) * 2;
            let expected = u64::from(sub.samples) * frame_size;
            if expected > sub.data_size {
                return Err(Error::invalid_format(format!(
                    "truncated PCM16 subsound {index}"
                )));
            }
            sub.data_size = if sub.samples == 0 {
                sub.data_size - sub.data_size % frame_size
            } else {
                expected
            };
        }
    }

    Ok(ParsedFsb {
        info: FsbInfo {
            version,
            codec,
            subsounds,
        },
        data_start,
    })
}

fn parse_name_table(table: &[u8], subsounds: &mut [SubsoundInfo]) -> Result<()> {
    if table.is_empty() {
        return Ok(());
    }
    let offsets_bytes = subsounds.len() * 4;
    let offsets = table
        .get(..offsets_bytes)
        .ok_or_else(|| Error::invalid_format("truncated FSB5 name offset table"))?;
    for (sub, &bytes) in subsounds.iter_mut().zip(offsets.as_chunks::<4>().0) {
        let off = u32::from_le_bytes(bytes) as usize;
        if off < offsets_bytes || off >= table.len() {
            return Err(Error::invalid_format(format!(
                "FSB5 name offset {off} out of range at subsound {}",
                sub.index
            )));
        }
        let tail = &table[off..];
        let search = &tail[..tail.len().min(MAX_SUBSOUND_NAME_BYTES + 1)];
        let end = search.iter().position(|&b| b == 0).unwrap_or(search.len());
        if end > MAX_SUBSOUND_NAME_BYTES {
            return Err(Error::limit(
                "fsb subsound name bytes",
                MAX_SUBSOUND_NAME_BYTES as u64,
                end as u64,
            ));
        }
        sub.name = (end != 0).then(|| String::from_utf8_lossy(&tail[..end]).into_owned());
    }
    Ok(())
}

pub(crate) fn strip_ext_ci<'a>(s: &'a str, ext: &str) -> Option<&'a str> {
    let prefix_len = s.len().checked_sub(ext.len())?;
    let (head, tail) = s.split_at_checked(prefix_len)?;
    tail.eq_ignore_ascii_case(ext).then_some(head)
}

/// Sanitize a subsound name into a cross-platform filename stem without extension.
fn sanitize_stem(raw: Option<&str>, index: usize) -> String {
    let fallback = || format!("subsound_{index:04}");
    let Some(raw) = raw else {
        return fallback();
    };
    let trimmed = raw.trim();
    let without_ext = strip_ext_ci(trimmed, ".wav")
        .or_else(|| strip_ext_ci(trimmed, ".ogg"))
        .or_else(|| strip_ext_ci(trimmed, ".mp3"))
        .unwrap_or(trimmed);

    let mut clean: String = without_ext
        .chars()
        .map(|ch| {
            if matches!(
                ch,
                '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\r' | '\n'
            ) || ch.is_control()
            {
                '_'
            } else {
                ch
            }
        })
        .collect();

    // Trim trailing spaces/dots (7 vanilla DST names end in `' '` or `'.'`).
    while clean.ends_with([' ', '.']) {
        clean.pop();
    }
    if clean.is_empty() || matches!(clean.as_str(), "." | "..") {
        return fallback();
    }
    let base = clean.split('.').next().unwrap_or(&clean);
    if WINDOWS_RESERVED
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(base))
    {
        clean.insert(0, '_');
    }
    clean
}

/// Produce deterministic, sanitized, collision-free filenames for every subsound in the bank.
pub(crate) fn subsound_filenames(
    subsounds: &[SubsoundInfo],
    format: AudioFormat,
) -> Result<Vec<String>> {
    let ext = format.extension();
    let stems: Vec<String> = subsounds
        .iter()
        .map(|s| sanitize_stem(s.name.as_deref(), s.index))
        .collect();

    let mut counts: HashMap<String, usize> = HashMap::with_capacity(stems.len());
    for stem in &stems {
        *counts.entry(stem.to_ascii_lowercase()).or_insert(0) += 1;
    }

    let mut used: HashSet<String> = HashSet::with_capacity(stems.len());
    let mut filenames = Vec::with_capacity(stems.len());
    for (subsound, stem) in subsounds.iter().zip(&stems) {
        let colliding = counts[&stem.to_ascii_lowercase()] > 1;
        let mut candidate = if colliding {
            format!("{stem}_{}.{ext}", subsound.index)
        } else {
            format!("{stem}.{ext}")
        };
        let mut suffix = 0usize;
        while !used.insert(candidate.to_ascii_lowercase()) {
            suffix += 1;
            candidate = format!("{stem}_{}_{suffix}.{ext}", subsound.index);
        }
        validate_relative_path(&candidate, "audio filename")?;
        filenames.push(candidate);
    }

    Ok(filenames)
}

/// Slice exact MPEG Layer III frames from an FMOD FSB5 payload.
///
/// FMOD pads each MPEG frame to a 4-byte boundary (16 bytes for >2 channels) and can leave stale
/// non-zero bytes (including `0xFF 0xFB`) in the padding gap, so we walk strictly by header length.
pub(super) fn mpeg_frames(mut data: &[u8], channels: u16) -> Result<impl Iterator<Item = &[u8]>> {
    let align = if channels > 2 { 16 } else { 4 };
    let first = mpeg_frame(data)?;
    Ok(std::iter::successors(Some(first), move |frame| {
        data = data.get(frame.len().next_multiple_of(align)..)?;
        // After the first valid frame, an invalid or short header can be trailing padding.
        mpeg_frame(data).ok()
    }))
}

fn mpeg_frame(data: &[u8]) -> Result<&[u8]> {
    const MPEG1_L3_BITRATES: [u32; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const MPEG2_L3_BITRATES: [u32; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    const MPEG1_RATES: [u32; 4] = [44_100, 48_000, 32_000, 0];
    const MPEG2_RATES: [u32; 4] = [22_050, 24_000, 16_000, 0];
    const MPEG25_RATES: [u32; 4] = [11_025, 12_000, 8_000, 0];

    let no_frame = || Error::invalid_format("no valid MPEG frames found in FSB5 subsound");
    let h = u32::from_be_bytes(*data.first_chunk().ok_or_else(no_frame)?);
    if h == 0 {
        return Err(no_frame());
    }
    if (h & 0xFFE0_0000) != 0xFFE0_0000 {
        return Err(Error::invalid_format(
            "FSB5 MPEG payload does not start with a valid frame sync",
        ));
    }
    let version_bits = (h >> 19) & 0x3;
    let layer_bits = (h >> 17) & 0x3;
    let bitrate_idx = ((h >> 12) & 0xF) as usize;
    let sr_idx = ((h >> 10) & 0x3) as usize;
    let padding = ((h >> 9) & 0x1) as usize;
    if version_bits == 1 || layer_bits != 1 {
        return Err(Error::unsupported(
            "unsupported non-Layer-III MPEG frame inside FSB5",
        ));
    }
    let (bitrate_kbps, sample_rate, coef) = match version_bits {
        3 => (
            MPEG1_L3_BITRATES[bitrate_idx],
            MPEG1_RATES[sr_idx],
            144usize,
        ),
        2 => (MPEG2_L3_BITRATES[bitrate_idx], MPEG2_RATES[sr_idx], 72usize),
        0 => (
            MPEG2_L3_BITRATES[bitrate_idx],
            MPEG25_RATES[sr_idx],
            72usize,
        ),
        _ => unreachable!(),
    };
    if bitrate_kbps == 0 || sample_rate == 0 {
        return Err(Error::invalid_format("invalid FSB5 MPEG frame header"));
    }
    let frame_len = (coef * bitrate_kbps as usize * 1000) / sample_rate as usize + padding;
    data.get(..frame_len).ok_or_else(no_frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsound_headers_and_chunks_cannot_borrow_bytes_from_the_name_table() {
        let mut bank = Vec::from(*b"FSB5");
        for field in [1u32, 1, 16, 6, 0, 2] {
            bank.extend_from_slice(&field.to_le_bytes());
        }
        bank.resize(FSB5_HEADER_SIZE, 0);
        bank.extend_from_slice(&17u64.to_le_bytes());
        bank.extend_from_slice(&((2u32 << 25) | (4 << 1)).to_le_bytes());
        bank.extend_from_slice(&24_000u32.to_le_bytes());
        for size in [7u32, 11, 15, 16] {
            bank[12..16].copy_from_slice(&size.to_le_bytes());
            let mut bytes = bank[..FSB5_HEADER_SIZE + size as usize].to_vec();
            bytes.extend_from_slice(b"\x04\0\0\0a\0");
            let parsed = parse_fsb5(&bytes);
            if size < 16 {
                assert!(matches!(parsed, Err(Error::InvalidFormat(_))));
            } else {
                let sub = &parsed.unwrap().info.subsounds[0];
                assert_eq!(sub.name.as_deref(), Some("a"));
                assert_eq!(sub.sample_rate, 24_000);
            }
        }
    }

    #[test]
    fn mpeg_ignores_sync_bytes_in_alignment_padding() {
        // A 128 kbps, 44.1 kHz MPEG-1 Layer III frame occupies 417 bytes.
        let mut frame = [0u8; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
        let padding = [0xff, 0xfb, 0x90];
        let data = [&frame[..], &padding, &frame, &padding, &frame[..4]].concat();
        assert!(mpeg_frames(&data, 2).unwrap().eq([&frame[..], &frame[..]]));
        assert!(mpeg_frames(&frame[..416], 2).is_err());
    }
}

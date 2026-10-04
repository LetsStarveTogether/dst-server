//! Pure-Rust FMOD FSB5 unpacking and transcoding to WAV (PCM16) and Ogg Opus (RFC 7845).

mod decode;
mod fsb5;
mod ogg_opus;
mod resample;
mod vorbis;
mod wav;

use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    AssetStore, Error, Result,
    io::{MAX_EXTRACT_TOTAL_BYTES, check_output, read_bounded_file, safe_join, write_atomic},
};

pub use fsb5::{AudioCodec, FsbInfo, MAX_FSB_BYTES, MAX_FSB_SUBSOUNDS, SubsoundInfo};
pub use ogg_opus::{MAX_OPUS_BITRATE, MIN_OPUS_BITRATE};

/// Maximum interleaved channel-samples decoded or resampled for a single subsound (256 MB f32).
pub const MAX_DECODED_SAMPLES: usize = 64_000_000;
const SAMPLE_RATES: std::ops::RangeInclusive<u32> = 1_000..=192_000;

/// Target output audio container/codec for transcoded FMOD subsounds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    /// Uncompressed 16-bit signed PCM RIFF WAVE (`.wav`), preserving native sample rate.
    #[default]
    Wav,
    /// Ogg Opus (`.opus`, RFC 7845), resampled from 1–192 kHz mono or stereo to 48 kHz.
    Opus,
}

impl AudioFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Opus => "opus",
        }
    }

    pub fn from_path(path: &Path) -> Result<Self> {
        match path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("wav") => Ok(Self::Wav),
            Some("opus") => Ok(Self::Opus),
            _ => Err(Error::invalid_path(format!(
                "audio output must end in .wav or .opus: {}",
                path.display()
            ))),
        }
    }
}

/// Validated WAV or Ogg Opus encoding settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioEncoding {
    format: AudioFormat,
    bitrate: Option<u32>,
}

impl AudioEncoding {
    pub const WAV: Self = Self {
        format: AudioFormat::Wav,
        bitrate: None,
    };
    pub const OPUS: Self = Self {
        format: AudioFormat::Opus,
        bitrate: None,
    };

    /// Only Opus accepts a bitrate in bits per second. Its defaults are
    /// 64 kbps for mono and 96 kbps for stereo.
    pub fn new(format: AudioFormat, bitrate: Option<u32>) -> Result<Self> {
        match (format, bitrate) {
            (_, None) | (AudioFormat::Opus, Some(MIN_OPUS_BITRATE..=MAX_OPUS_BITRATE)) => {
                Ok(Self { format, bitrate })
            }
            (AudioFormat::Wav, Some(_)) => Err(Error::invalid_format(
                "bitrate option is only supported for Opus output, not WAV",
            )),
            (AudioFormat::Opus, Some(bps)) => Err(Error::invalid_format(format!(
                "Opus bitrate {bps} out of range ({MIN_OPUS_BITRATE}..={MAX_OPUS_BITRATE})"
            ))),
        }
    }
}

/// Decoded interleaved floating-point PCM audio (`[-1.0, 1.0]`).
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedAudio {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Reference to one subsound inside an FSB5 bank by zero-based index or name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubsoundRef<'a> {
    Index(usize),
    Name(Cow<'a, str>),
}

impl From<usize> for SubsoundRef<'static> {
    fn from(index: usize) -> Self {
        Self::Index(index)
    }
}

impl<'a> From<&'a str> for SubsoundRef<'a> {
    fn from(name: &'a str) -> Self {
        Self::Name(Cow::Borrowed(name))
    }
}

/// Summary returned after unpacking an FSB5 bank to disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioExtractReport {
    pub output: PathBuf,
    pub format: AudioFormat,
    pub tracks_written: usize,
    pub total_bytes: u64,
}

/// Parsed FSB5 sound bank handle for inspecting, decoding, transcoding, or unpacking subsounds.
pub struct FsbBank<'a> {
    info: FsbInfo,
    data_start: usize,
    raw: Cow<'a, [u8]>,
}

impl FsbBank<'static> {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::parse(read_bounded_file(path.as_ref(), MAX_FSB_BYTES)?)
    }
}

impl<'a> FsbBank<'a> {
    /// Borrow a byte slice or take ownership of an existing buffer.
    pub fn parse(raw: impl Into<Cow<'a, [u8]>>) -> Result<Self> {
        let raw = raw.into();
        let parsed = fsb5::parse_fsb5(&raw)?;
        Ok(Self {
            info: parsed.info,
            data_start: parsed.data_start,
            raw,
        })
    }

    pub fn info(&self) -> &FsbInfo {
        &self.info
    }

    /// Resolve a zero-based index or subsound name (case-insensitive, optional `.wav` strip).
    /// Returns `Conflict` if a name matches multiple subsounds in the bank.
    pub fn resolve<'s>(&self, subsound: impl Into<SubsoundRef<'s>>) -> Result<usize> {
        match subsound.into() {
            SubsoundRef::Index(index) => {
                if index < self.info.subsounds.len() {
                    Ok(index)
                } else {
                    Err(Error::not_found(format!(
                        "subsound index {index} out of range (bank has {})",
                        self.info.subsounds.len()
                    )))
                }
            }
            SubsoundRef::Name(query) => {
                let needle = query.trim();
                let needle_no_wav = fsb5::strip_ext_ci(needle, ".wav").unwrap_or(needle);
                let mut exact = Vec::new();
                let mut loose = Vec::new();
                for s in &self.info.subsounds {
                    let Some(name) = s.name.as_deref() else {
                        continue;
                    };
                    let trimmed = name.trim();
                    if trimmed.eq_ignore_ascii_case(needle) {
                        exact.push(s.index);
                    } else if fsb5::strip_ext_ci(trimmed, ".wav")
                        .unwrap_or(trimmed)
                        .eq_ignore_ascii_case(needle_no_wav)
                    {
                        loose.push(s.index);
                    }
                }
                let matches = if !exact.is_empty() { exact } else { loose };
                match matches.as_slice() {
                    [] => Err(Error::not_found(format!("subsound {query:?}"))),
                    [only] => Ok(*only),
                    [first, second, ..] => Err(Error::Conflict(format!(
                        "subsound name {query:?} is ambiguous (matches indices {first} and {second}); select by index"
                    ))),
                }
            }
        }
    }

    /// Deterministic, sanitized, collision-free output filenames for every subsound in this bank.
    pub fn subsound_filenames(&self, format: AudioFormat) -> Result<Vec<String>> {
        fsb5::subsound_filenames(&self.info.subsounds, format)
    }

    fn payload(&self, subsound: &SubsoundInfo) -> &[u8] {
        let start = self.data_start + subsound.data_offset as usize;
        let end = start + subsound.data_size as usize;
        &self.raw[start..end]
    }

    /// Decode one subsound into interleaved `f32` PCM (`[-1.0, 1.0]`).
    pub fn decode_pcm<'s>(&self, subsound: impl Into<SubsoundRef<'s>>) -> Result<DecodedAudio> {
        let index = self.resolve(subsound)?;
        let info = &self.info.subsounds[index];
        decode::decode_subsound(self.info.codec, info, self.payload(info))
    }

    /// Decode and transcode one subsound into WAV or Ogg Opus bytes.
    pub fn transcode<'s>(
        &self,
        subsound: impl Into<SubsoundRef<'s>>,
        encoding: AudioEncoding,
    ) -> Result<Vec<u8>> {
        self.encode_subsound(&self.info.subsounds[self.resolve(subsound)?], encoding)
    }

    fn encode_subsound(&self, sub: &SubsoundInfo, encoding: AudioEncoding) -> Result<Vec<u8>> {
        let payload = self.payload(sub);
        if self.info.codec == AudioCodec::Pcm16 && encoding.format == AudioFormat::Wav {
            return wav::encode_pcm16_wav(sub.sample_rate, sub.channels, payload);
        }
        let pcm = decode::decode_subsound(self.info.codec, sub, payload)?;
        encode_audio(&pcm, encoding)
    }

    /// Check all output paths before writing the first track.
    pub fn extract_to(
        &self,
        destination: impl AsRef<Path>,
        encoding: AudioEncoding,
        overwrite: bool,
    ) -> Result<AudioExtractReport> {
        let dest = destination.as_ref();
        let filenames = self.subsound_filenames(encoding.format)?;
        let targets: Vec<_> = filenames
            .iter()
            .map(|name| {
                let path = safe_join(dest, name)?;
                check_output(&path, overwrite)?;
                Ok(path)
            })
            .collect::<Result<_>>()?;

        let total_bytes = AtomicU64::new(0);
        targets
            .par_iter()
            .zip(&self.info.subsounds)
            .try_for_each(|(path, sub)| {
                let encoded = self.encode_subsound(sub, encoding)?;
                let next_total = total_bytes
                    .fetch_add(encoded.len() as u64, Ordering::Relaxed)
                    .saturating_add(encoded.len() as u64);
                if next_total > MAX_EXTRACT_TOTAL_BYTES {
                    return Err(Error::limit(
                        "extract total bytes",
                        MAX_EXTRACT_TOTAL_BYTES,
                        next_total,
                    ));
                }
                write_atomic(path, &encoded, overwrite)
            })?;

        Ok(AudioExtractReport {
            output: dest.to_path_buf(),
            format: encoding.format,
            tracks_written: targets.len(),
            total_bytes: total_bytes.into_inner(),
        })
    }
}

/// Inspect an FSB5 sound bank's header and subsound table without decoding audio payloads.
pub fn inspect_fsb(data: &[u8]) -> Result<FsbInfo> {
    Ok(fsb5::parse_fsb5(data)?.info)
}

/// Encode decoded PCM audio into WAV or Ogg Opus bytes.
/// Opus accepts mono or stereo input at 1,000–192,000 Hz and limits resampled
/// output to [`MAX_DECODED_SAMPLES`] interleaved samples.
pub fn encode_audio(pcm: &DecodedAudio, encoding: AudioEncoding) -> Result<Vec<u8>> {
    match encoding.format {
        AudioFormat::Wav => wav::encode_wav(pcm),
        AudioFormat::Opus => ogg_opus::encode_ogg_opus(pcm, encoding.bitrate),
    }
}

fn resolve_bank_path(store: &AssetStore, bank: &str) -> Result<String> {
    let trimmed = bank.trim().trim_start_matches("./");
    for candidate in [
        trimmed.to_string(),
        format!("sound/{trimmed}"),
        format!("{trimmed}.fsb"),
        format!("sound/{trimmed}.fsb"),
    ] {
        if store.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err(Error::not_found(format!("sound bank {bank:?}")))
}

impl AssetStore {
    /// Open an FSB5 sound bank from this store (accepts `"sound/wendy.fsb"`, `"wendy.fsb"`, or `"wendy"`).
    pub fn open_fsb(&self, bank: &str) -> Result<FsbBank<'static>> {
        let path = resolve_bank_path(self, bank)?;
        FsbBank::parse(self.read(&path)?)
    }

    /// Inspect an FSB5 sound bank inside this store without decoding audio payloads.
    pub fn inspect_audio(&self, bank: &str) -> Result<FsbInfo> {
        let path = resolve_bank_path(self, bank)?;
        inspect_fsb(&self.read(&path)?)
    }
}

#[cfg(test)]
mod tests {
    use std::{f32::consts::TAU, io::Cursor};

    use ogg::PacketReader;
    use rusty_opus::OpusDecoder;

    use super::*;

    fn verify_and_decode_ogg_opus(bytes: &[u8]) -> (u16, u32, Vec<f32>) {
        // PacketReader validates CRCs but doesn't expose page sequence numbers or lacing.
        let mut reader = PacketReader::new(Cursor::new(bytes));
        let mut sequence = 0u32;
        let mut next_packet = || {
            let offset = reader.get_ref().position() as usize;
            let packet = reader.read_packet_expected().unwrap();
            assert_eq!(packet.stream_serial(), 1);
            if packet.first_in_page() {
                let page = &bytes[offset..];
                assert_eq!(&page[..5], b"OggS\0");
                assert_eq!(&page[18..22], &sequence.to_le_bytes());
                sequence += 1;
                let lacing = &page[27..27 + usize::from(page[26])];
                assert_ne!(lacing.last(), Some(&255), "packet spans pages");
                assert!(lacing.iter().filter(|&&len| len < 255).count() <= 50);
            }
            packet
        };

        let head = next_packet();
        assert!(head.first_in_stream() && head.last_in_page());
        assert_eq!(head.absgp_page(), 0);
        assert_eq!(head.data.len(), 19);
        assert_eq!(&head.data[..9], b"OpusHead\x01");
        let channels = u16::from(head.data[9]);
        let pre_skip = u16::from_le_bytes(head.data[10..12].try_into().unwrap());
        assert_eq!(pre_skip, 120);
        let input_sr = u32::from_le_bytes(head.data[12..16].try_into().unwrap());
        assert_eq!(&head.data[16..], &[0, 0, 0]);

        let tags = next_packet();
        assert!(tags.first_in_page() && tags.last_in_page());
        assert_eq!(tags.absgp_page(), 0);
        assert_eq!(
            tags.data.as_slice(),
            b"OpusTags\x0a\0\0\0dst-assets\0\0\0\0"
        );

        let ch = usize::from(channels);
        let mut decoder = OpusDecoder::new(48_000, ch).unwrap();
        let mut decoded = Vec::new();
        let mut frame = vec![0.0; 960 * ch];
        let end = loop {
            let packet = next_packet();
            assert_eq!(decoder.decode(&packet.data, 960, &mut frame).unwrap(), 960);
            decoded.extend_from_slice(&frame);
            if packet.last_in_stream() {
                break packet.absgp_page() as usize;
            }
            if packet.last_in_page() {
                assert_eq!(packet.absgp_page() as usize, decoded.len() / ch);
            }
        };
        assert!(reader.read_packet().unwrap().is_none());
        assert!((end..end + 960).contains(&(decoded.len() / ch)));
        (
            channels,
            input_sr,
            decoded[usize::from(pre_skip) * ch..end * ch].to_vec(),
        )
    }

    #[test]
    fn opus_trims_empty_short_and_frame_boundary_clips() {
        for (sample_rate, frames, expected) in [
            (48_000, 0, 0),
            (44_100, 1, 2),
            (44_100, 147, 160),
            (48_000, 840, 840),
            (48_000, 841, 841),
            (48_000, 960, 960),
        ] {
            let audio = DecodedAudio {
                sample_rate,
                channels: 1,
                samples: vec![0.0; frames],
            };
            let ogg = encode_audio(&audio, AudioEncoding::OPUS).unwrap();
            let (ch, sr, decoded) = verify_and_decode_ogg_opus(&ogg);
            assert_eq!((ch, sr, decoded.len()), (1, sample_rate, expected));
        }
    }

    #[test]
    fn opus_preserves_impulse_timing_across_bitrates() {
        let mut impulse = vec![0.0f32; 4800];
        impulse[1000] = 0.8;
        let audio = DecodedAudio {
            sample_rate: 48_000,
            channels: 1,
            samples: impulse,
        };
        for bitrate in [MIN_OPUS_BITRATE, 12_000, 96_000] {
            let encoding = AudioEncoding::new(AudioFormat::Opus, Some(bitrate)).unwrap();
            let ogg = encode_audio(&audio, encoding).unwrap();
            let (ch, sr, decoded) = verify_and_decode_ogg_opus(&ogg);
            assert_eq!((ch, sr, decoded.len()), (1, 48_000, 4800));
            let peak_idx = decoded
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
                .unwrap()
                .0;
            assert!(
                peak_idx.abs_diff(1000) <= 4,
                "{bitrate} bps impulse peak at {peak_idx}, expected ~1000"
            );
        }
    }

    #[test]
    fn opus_resamples_stereo_sines_without_clipping() {
        let frames = 44_100 / 4; // 0.25 s
        let mut samples = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / 44_100.0;
            samples.push((TAU * 440.0 * t).sin() * 0.5);
            samples.push((TAU * 880.0 * t).sin() * 0.5);
        }
        let stereo = DecodedAudio {
            sample_rate: 44_100,
            channels: 2,
            samples,
        };
        let ogg = encode_audio(&stereo, AudioEncoding::OPUS).unwrap();
        let (ch, sr, decoded) = verify_and_decode_ogg_opus(&ogg);
        assert_eq!((ch, sr), (2, 44_100));
        assert_eq!(decoded.len(), 12_000 * 2);
        let max_abs = decoded.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(
            max_abs > 0.35 && max_abs < 0.85,
            "unexpected peak {max_abs}"
        );
        let rms = (decoded.iter().map(|&x| x * x).sum::<f32>() / decoded.len() as f32).sqrt();
        assert!(rms > 0.25 && rms < 0.45, "unexpected RMS {rms}");
    }

    #[test]
    fn opus_pages_keep_packets_whole_at_default_and_max_bitrate() {
        let long_frames = 48_000 * 3 / 2;
        let mut rich = Vec::with_capacity(long_frames * 2);
        let mut rng = 0x1234_5678u32;
        for _ in 0..long_frames * 2 {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let s = ((rng >> 16) as f32 / 32768.0) - 1.0;
            rich.push(s * 0.6);
        }
        let audio = DecodedAudio {
            sample_rate: 48_000,
            channels: 2,
            samples: rich,
        };
        for opts in [
            AudioEncoding::OPUS,
            AudioEncoding::new(AudioFormat::Opus, Some(MAX_OPUS_BITRATE)).unwrap(),
        ] {
            let ogg = encode_audio(&audio, opts).unwrap();
            let (ch, sr, decoded) = verify_and_decode_ogg_opus(&ogg);
            assert_eq!((ch, sr, decoded.len()), (2, 48_000, long_frames * 2));
        }
    }

    #[test]
    fn mpeg_rejects_a_corrupt_middle_frame() {
        // Stereo MPEG-1 Layer III silence at 128 kbps, 44.1 kHz, padded from 417 to 420 bytes.
        let mut frame = [0u8; 420];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
        let mut fsb = Vec::from(*b"FSB5");
        for field in [1u32, 1, 8, 0, 3 * 420, 11] {
            fsb.extend_from_slice(&field.to_le_bytes());
        }
        fsb.resize(60, 0);
        let header = (8u64 << 1) | (1 << 5) | ((3 * 1152) << 34);
        fsb.extend_from_slice(&header.to_le_bytes());
        fsb.extend_from_slice(&frame.repeat(3));
        let bank = FsbBank::parse(fsb.as_slice()).unwrap();
        assert_eq!(bank.decode_pcm(0).unwrap().samples.len(), 3 * 1152 * 2);

        fsb[68 + 420] = 0;
        let bank = FsbBank::parse(fsb).unwrap();
        assert!(matches!(
            bank.transcode(0, AudioEncoding::WAV),
            Err(Error::InvalidFormat(_))
        ));
    }

    #[test]
    fn rejects_invalid_decoded_audio_and_resolves_wav_suffixed_names() {
        for bad in [
            DecodedAudio {
                sample_rate: 0,
                channels: 1,
                samples: vec![0.0],
            },
            DecodedAudio {
                sample_rate: 48_000,
                channels: 0,
                samples: vec![],
            },
            DecodedAudio {
                sample_rate: 48_000,
                channels: 2,
                samples: vec![0.0, 0.1, 0.2],
            },
        ] {
            assert!(encode_audio(&bad, AudioEncoding::WAV).is_err());
            assert!(encode_audio(&bad, AudioEncoding::OPUS).is_err());
        }

        // Synthetic 1-subsound PCM16 FSB5 whose stored name has ".wav" (like goosemoose.fsb).
        let pcm = vec![0u8; 64];
        let hdr = (8u64 << 1) | (32u64 << 34);
        let name_tbl = [4u32.to_le_bytes().as_slice(), b"moosling_elecegg_2.wav\0"].concat();
        let mut fsb = Vec::new();
        fsb.extend_from_slice(b"FSB5");
        for field in [1u32, 1, 8, name_tbl.len() as u32, pcm.len() as u32, 2] {
            fsb.extend_from_slice(&field.to_le_bytes());
        }
        fsb.resize(60, 0);
        fsb.extend_from_slice(&hdr.to_le_bytes());
        fsb.extend_from_slice(&name_tbl);
        fsb.extend_from_slice(&pcm);

        // A bank may pad a track but may not declare more frames than it stores.
        for frames in [0u64, 31, 32, 33] {
            fsb[60..68].copy_from_slice(&((8 << 1) | (frames << 34)).to_le_bytes());
            if frames > 32 {
                assert!(matches!(inspect_fsb(&fsb), Err(Error::InvalidFormat(_))));
                continue;
            }
            let bank = FsbBank::parse(fsb.as_slice()).unwrap();
            let count = if frames == 0 { 32 } else { frames as usize };
            assert_eq!(bank.decode_pcm(0).unwrap().samples.len(), count);
            assert_eq!(
                bank.transcode(0, AudioEncoding::WAV).unwrap().len(),
                44 + 2 * count
            );
        }
        fsb[60..68].copy_from_slice(&hdr.to_le_bytes());
        let bank = FsbBank::parse(fsb.as_slice()).unwrap();
        assert_eq!(bank.resolve("moosling_elecegg_2").unwrap(), 0);
        assert_eq!(bank.resolve("moosling_elecegg_2.WAV").unwrap(), 0);

        // 6-channel FSB5 header (channels bits 5..=6 = 0b10) must be rejected as unsupported.
        let hdr_6ch = (8u64 << 1) | (2u64 << 5) | (32u64 << 34);
        fsb[60..68].copy_from_slice(&hdr_6ch.to_le_bytes());
        assert!(matches!(FsbBank::parse(fsb), Err(Error::Unsupported(_))));
    }

    #[test]
    fn wav_rejects_bitrate_and_roundtrips_pcm16_samples() {
        let audio = DecodedAudio {
            sample_rate: 22_050,
            channels: 1,
            samples: vec![0.0, 0.5, -0.5, 0.25],
        };
        for (format, bitrate) in [
            (AudioFormat::Wav, 64_000),
            (AudioFormat::Opus, MIN_OPUS_BITRATE - 1),
            (AudioFormat::Opus, MAX_OPUS_BITRATE + 1),
        ] {
            assert!(matches!(
                AudioEncoding::new(format, Some(bitrate)),
                Err(Error::InvalidFormat(_))
            ));
        }
        let wav = encode_audio(&audio, AudioEncoding::WAV).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 22_050);
        assert_eq!(wav.len(), 44 + 8);
    }

    #[test]
    fn sanitizes_trailing_dots_spaces_and_disambiguates_duplicate_names() {
        let mk = |index, name: &str| SubsoundInfo {
            index,
            name: Some(name.into()),
            sample_rate: 44_100,
            channels: 1,
            samples: 100,
            duration_ms: 2,
            data_offset: 0,
            data_size: 200,
            loop_range: None,
            vorbis_crc32: None,
        };
        let names = fsb5::subsound_filenames(
            &[
                mk(0, "WX_module_equip "),
                mk(1, "DSEvent1_Lootbox_2Classy_C#maj_V2."),
                mk(2, "branchfoley_v2_1"),
                mk(3, "BRANCHFOLEY_V2_1"),
                mk(4, "CON"),
            ],
            AudioFormat::Opus,
        )
        .unwrap();
        assert_eq!(
            names,
            vec![
                "WX_module_equip.opus",
                "DSEvent1_Lootbox_2Classy_C#maj_V2.opus",
                "branchfoley_v2_1_2.opus",
                "BRANCHFOLEY_V2_1_3.opus",
                "_CON.opus",
            ]
        );
    }

    #[test]
    #[ignore = "requires a DST client in /opt/dst-client"]
    fn decodes_and_transcodes_real_dst_sound_banks_across_all_codecs() {
        let sound_dir = Path::new("/opt/dst-client/data/sound");
        // 1. Inspect EVERY .fsb bank (157 banks, 21,029 subsounds) and verify sanitized filenames.
        let mut total_banks = 0usize;
        let mut total_subsounds = 0usize;
        let mut codecs_seen = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(sound_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("fsb") {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let bank = FsbBank::parse(bytes).unwrap();
            total_banks += 1;
            total_subsounds += bank.info().subsounds.len();
            codecs_seen.insert(format!("{:?}", bank.info().codec));
            assert_eq!(
                bank.subsound_filenames(AudioFormat::Opus).unwrap().len(),
                bank.info().subsounds.len()
            );
        }
        assert!(total_banks >= 150, "expected full DST sound dir");
        assert!(total_subsounds >= 20_000);
        assert!(codecs_seen.contains("Pcm16"));
        assert!(codecs_seen.contains("Mpeg"));
        assert!(codecs_seen.contains("Vorbis"));

        // 2. Decode & transcode representative banks covering Vorbis, PCM16 (incl. 96 kHz & odd
        //    3642 Hz rates), and MPEG/MP3 (woodrow.fsb with 4-byte padded frames!).
        for (file, idx) in [
            ("frog.fsb", 0),    // Vorbis
            ("aqol.fsb", 0),    // PCM16 @ 96,000 Hz
            ("meta4.fsb", 9),   // PCM16 @ 3,642 Hz (67 ms)
            ("woodrow.fsb", 0), // MPEG / MP3 (4-byte padded frames)
            ("woodrow.fsb", 1), // MPEG / MP3 (has trailing 0xFF 0xFB padding bytes!)
        ] {
            let bank = FsbBank::parse(std::fs::read(sound_dir.join(file)).unwrap()).unwrap();
            let wav = bank.transcode(idx, AudioEncoding::WAV).unwrap();
            assert_eq!(&wav[..4], b"RIFF", "{file}[{idx}] WAV magic");
            let opus = bank.transcode(idx, AudioEncoding::OPUS).unwrap();
            let (ch, sr, decoded) = verify_and_decode_ogg_opus(&opus);
            let sub = &bank.info().subsounds[idx];
            assert_eq!(ch, sub.channels, "{file}[{idx}] channels");
            assert_eq!(sr, sub.sample_rate, "{file}[{idx}] input_sample_rate");
            assert!(!decoded.is_empty(), "{file}[{idx}] non-empty Opus decode");
            let max_abs = decoded.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
            assert!(
                max_abs.is_finite() && max_abs <= 1.5,
                "{file}[{idx}] bad decoded peak {max_abs}"
            );
        }
    }
}

//! Ogg Opus encoding (RFC 7845) with 20 ms packets and gapless end trimming.

use ogg::{
    PacketWriteEndInfo::{EndPage, EndStream, NormalPacket},
    PacketWriter,
};
use rusty_opus::{Application, OpusEncoder};

use crate::{Error, Result};

use super::{
    DecodedAudio,
    resample::{OPUS_SAMPLE_RATE, resample_to_48k},
};

pub const MIN_OPUS_BITRATE: u32 = 6_000;
pub const MAX_OPUS_BITRATE: u32 = 510_000;
const DEFAULT_MONO_BITRATE: u32 = 64_000;
const DEFAULT_STEREO_BITRATE: u32 = 96_000;

const OPUS_FRAME_SAMPLES: usize = 960;
const MAX_PACKET_BYTES: usize = 4_000;
const PACKETS_PER_OGG_PAGE: usize = 50;
const OGG_SERIAL: u32 = 1;
const OGG_VENDOR: &[u8] = b"dst-assets";

// RestrictedLowDelay keeps every bitrate in CELT mode with 2.5 ms of overlap at 48 kHz.
const ENCODER_PRE_SKIP: u16 = 120;

pub(super) fn encode_ogg_opus(audio: &DecodedAudio, bitrate: Option<u32>) -> Result<Vec<u8>> {
    let pcm = resample_to_48k(audio)?;
    let channels = usize::from(audio.channels);
    let mut encoder = OpusEncoder::new(
        OPUS_SAMPLE_RATE as i32,
        channels,
        Application::RestrictedLowDelay,
    )
    .map_err(|err| Error::invalid_format(format!("init Opus encoder: {err}")))?;
    encoder.bitrate_bps = bitrate.unwrap_or(if channels == 1 {
        DEFAULT_MONO_BITRATE
    } else {
        DEFAULT_STEREO_BITRATE
    }) as i32;

    let mut writer = PacketWriter::new(Vec::new());
    let head = [
        b"OpusHead".as_slice(),
        &[1, audio.channels as u8],
        &ENCODER_PRE_SKIP.to_le_bytes(),
        &audio.sample_rate.to_le_bytes(),
        &[0, 0, 0], // zero gain, channel mapping family 0
    ]
    .concat();
    writer.write_packet(head, OGG_SERIAL, EndPage, 0)?;
    let tags = [
        b"OpusTags".as_slice(),
        &(OGG_VENDOR.len() as u32).to_le_bytes(),
        OGG_VENDOR,
        &0u32.to_le_bytes(), // no user comments
    ]
    .concat();
    writer.write_packet(tags, OGG_SERIAL, EndPage, 0)?;

    // Flush the encoder overlap even for an empty clip. Only the last frames need padding.
    let end_granule = pcm.len() / channels + usize::from(ENCODER_PRE_SKIP);
    let packet_count = end_granule.div_ceil(OPUS_FRAME_SAMPLES);
    let frame_len = OPUS_FRAME_SAMPLES * channels;
    let mut frames = pcm.chunks(frame_len);
    let mut padded = vec![0.0; frame_len];
    let mut buf = [0; MAX_PACKET_BYTES];
    let mut encode = |idx: usize| -> Result<Vec<u8>> {
        let mut frame = frames.next().unwrap_or_default();
        if frame.len() < frame_len {
            padded[..frame.len()].copy_from_slice(frame);
            padded[frame.len()..].fill(0.0);
            frame = &padded;
        }
        let written = encoder
            .encode(frame, OPUS_FRAME_SAMPLES, &mut buf)
            .map_err(|err| Error::invalid_format(format!("encode Opus frame {idx}: {err}")))?;
        Ok(buf[..written].to_vec())
    };

    // Look ahead one packet to end each page before a packet would span two pages.
    let mut packet = encode(0)?;
    let mut page_packets = 1;
    let mut page_segments = packet.len() / 255 + 1;
    for idx in 1..packet_count {
        let next = encode(idx)?;
        let segments = next.len() / 255 + 1;
        let end = if page_packets == PACKETS_PER_OGG_PAGE || page_segments + segments > 255 {
            page_packets = 0;
            page_segments = 0;
            EndPage
        } else {
            NormalPacket
        };
        writer.write_packet(packet, OGG_SERIAL, end, (idx * OPUS_FRAME_SAMPLES) as u64)?;
        packet = next;
        page_packets += 1;
        page_segments += segments;
    }
    writer.write_packet(packet, OGG_SERIAL, EndStream, end_granule as u64)?;
    Ok(writer.into_inner())
}

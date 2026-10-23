//! Pure-Rust FSB5 subsound decoders (`PCM16`, `Vorbis`, and `MPEG`/MP3 via Symphonia).

use symphonia_bundle_mp3::MpaDecoder;
use symphonia_codec_vorbis::VorbisDecoder;
use symphonia_core::{
    audio::{Audio, GenericAudioBufferRef},
    codecs::audio::{
        AudioCodecParameters, AudioDecoder, AudioDecoderOptions,
        well_known::{CODEC_ID_MP3, CODEC_ID_VORBIS},
    },
    packet::PacketRef,
    units::{Duration, Timestamp},
};

use crate::{Error, Result, io::take_array};

use super::{
    DecodedAudio, MAX_DECODED_SAMPLES,
    fsb5::{AudioCodec, SubsoundInfo, mpeg_frames},
    vorbis,
};

pub(crate) fn decode_subsound(
    codec: AudioCodec,
    subsound: &SubsoundInfo,
    payload: &[u8],
) -> Result<DecodedAudio> {
    let channels = usize::from(subsound.channels);
    let expected_samples = if codec == AudioCodec::Pcm16 {
        payload.len() / 2
    } else {
        (subsound.samples as usize)
            .checked_mul(channels)
            .ok_or_else(|| Error::invalid_format("FSB5 sample count overflow"))?
    };
    if expected_samples > MAX_DECODED_SAMPLES {
        return Err(Error::limit(
            "decoded audio samples",
            MAX_DECODED_SAMPLES as u64,
            expected_samples as u64,
        ));
    }

    // A tiny payload can still claim MAX_DECODED_SAMPLES in its header.
    let capacity = expected_samples.min(payload.len().saturating_mul(16).max(4_096));
    let mut samples = match codec {
        AudioCodec::Pcm16 => payload
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&bytes| f32::from(i16::from_le_bytes(bytes)) / 32768.0)
            .collect(),
        AudioCodec::Vorbis => {
            let mut params = AudioCodecParameters::new();
            params
                .for_codec(CODEC_ID_VORBIS)
                .with_sample_rate(subsound.sample_rate)
                .with_extra_data(vorbis::extra_data(subsound)?);
            let decoder = VorbisDecoder::try_new(&params, &AudioDecoderOptions::default())
                .map_err(|err| Error::invalid_format(format!("init Vorbis decoder: {err}")))?;
            decode_packets(
                decoder,
                vorbis_packets(payload),
                "Vorbis packet",
                channels,
                capacity,
            )?
        }
        AudioCodec::Mpeg => {
            let frames = mpeg_frames(payload, subsound.channels)?;
            let mut params = AudioCodecParameters::new();
            params
                .for_codec(CODEC_ID_MP3)
                .with_sample_rate(subsound.sample_rate);
            let decoder = MpaDecoder::try_new(&params, &AudioDecoderOptions::default())
                .map_err(|err| Error::invalid_format(format!("init MPEG decoder: {err}")))?;
            let pcm = decode_packets(decoder, frames.map(Ok), "MPEG frame", channels, capacity)?;
            // An invalid frame header can only be padding after the declared audio ends.
            if pcm.len() < expected_samples {
                return Err(Error::invalid_format(format!(
                    "truncated MPEG subsound {}",
                    subsound.index
                )));
            }
            pcm
        }
    };
    if expected_samples > 0 {
        samples.truncate(expected_samples);
    }

    Ok(DecodedAudio {
        sample_rate: subsound.sample_rate,
        channels: subsound.channels,
        samples,
    })
}

fn vorbis_packets(mut payload: &[u8]) -> impl Iterator<Item = Result<&[u8]>> {
    std::iter::from_fn(move || {
        // The final packet may be followed by a single alignment byte.
        let len = usize::from(u16::from_le_bytes(take_array(&mut payload)?));
        if len == 0 {
            return None;
        }
        Some(
            payload
                .split_off(..len)
                .ok_or_else(|| Error::invalid_format("truncated FSB5 Vorbis packet")),
        )
    })
}

fn decode_packets<'a>(
    mut decoder: impl AudioDecoder,
    packets: impl Iterator<Item = Result<&'a [u8]>>,
    kind: &str,
    channels: usize,
    capacity: usize,
) -> Result<Vec<f32>> {
    let mut out = Vec::with_capacity(capacity);
    for bytes in packets {
        let pkt = PacketRef::new(0, Timestamp::ZERO, Duration::ZERO, bytes?);
        let decoded = decoder
            .decode_ref(&pkt)
            .map_err(|err| Error::invalid_format(format!("decode FSB5 {kind}: {err}")))?;
        let GenericAudioBufferRef::F32(buf) = decoded else {
            return Err(Error::invalid_format("unexpected non-f32 Symphonia buffer"));
        };
        if buf.num_planes() != channels {
            return Err(Error::invalid_format(format!(
                "decoded channel count {} disagrees with FSB5 header {channels}",
                buf.num_planes()
            )));
        }
        let start = out.len();
        let end = start.saturating_add(buf.samples_interleaved());
        if end > MAX_DECODED_SAMPLES {
            return Err(Error::limit(
                "decoded audio samples",
                MAX_DECODED_SAMPLES as u64,
                end as u64,
            ));
        }
        out.resize(end, 0.0);
        buf.copy_to_slice_interleaved(&mut out[start..]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vorbis_stops_at_padding_but_rejects_a_short_packet() {
        for tail in [&[][..], &[0xff], &[0, 0, 4, 0]] {
            let payload = [&b"\x03\0abc\x02\0de"[..], tail].concat();
            let packets = vorbis_packets(&payload)
                .collect::<Result<Vec<_>>>()
                .unwrap();
            assert_eq!(packets, [&b"abc"[..], b"de"]);
        }
        assert!(matches!(
            vorbis_packets(b"\x02\0a").next(),
            Some(Err(Error::InvalidFormat(_)))
        ));
    }
}

//! Zero-dependency RIFF/WAVE 16-bit signed PCM encoder.

use crate::{Error, Result};

use super::DecodedAudio;

fn write_wav_header(
    out: &mut Vec<u8>,
    sample_rate: u32,
    channels: u16,
    data_bytes: usize,
) -> Result<()> {
    if sample_rate == 0 || channels == 0 {
        return Err(Error::invalid_format(
            "WAV sample rate and channel count must be positive",
        ));
    }
    let data_u32 = u32::try_from(data_bytes)
        .ok()
        .filter(|&n| n <= u32::MAX - 36)
        .ok_or_else(|| {
            Error::limit(
                "wav payload bytes",
                u64::from(u32::MAX - 36),
                data_bytes as u64,
            )
        })?;
    let block_align = channels
        .checked_mul(2)
        .ok_or_else(|| Error::invalid_format("invalid WAV channel count"))?;
    let byte_rate = sample_rate
        .checked_mul(u32::from(block_align))
        .ok_or_else(|| Error::invalid_format("WAV byte rate overflow"))?;

    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(data_u32 + 36).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // format tag = PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_u32.to_le_bytes());
    Ok(())
}

/// Fast path for FSB5 Mode 2 (`PCM16`): wrap raw little-endian 16-bit PCM directly.
pub(crate) fn encode_pcm16_wav(
    sample_rate: u32,
    channels: u16,
    pcm16_le: &[u8],
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(44 + pcm16_le.len());
    write_wav_header(&mut out, sample_rate, channels, pcm16_le.len())?;
    out.extend_from_slice(pcm16_le);
    Ok(out)
}

/// Encode interleaved `f32` audio (`[-1.0, 1.0]`) to a standard 16-bit PCM `.wav` file.
pub(crate) fn encode_wav(audio: &DecodedAudio) -> Result<Vec<u8>> {
    if audio.channels == 0
        || !audio
            .samples
            .len()
            .is_multiple_of(usize::from(audio.channels))
    {
        return Err(Error::invalid_format(
            "WAV sample buffer is not aligned to channel count",
        ));
    }
    let data_bytes = audio
        .samples
        .len()
        .checked_mul(2)
        .ok_or_else(|| Error::invalid_format("WAV byte count overflow"))?;
    let mut out = Vec::with_capacity(44 + data_bytes);
    write_wav_header(&mut out, audio.sample_rate, audio.channels, data_bytes)?;
    for &sample in &audio.samples {
        let clamped = (sample * 32768.0).clamp(-32768.0, 32767.0).round() as i16;
        out.extend_from_slice(&clamped.to_le_bytes());
    }
    Ok(out)
}

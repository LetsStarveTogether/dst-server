//! Convert interleaved PCM to the 48 kHz Opus time base.

use std::borrow::Cow;

use rubato::{
    Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction, audioadapter_buffers::direct::InterleavedSlice,
};

use super::{DecodedAudio, MAX_DECODED_SAMPLES, SAMPLE_RATES};
use crate::{Error, Result};

pub(super) const OPUS_SAMPLE_RATE: u32 = 48_000;

pub(super) fn resample_to_48k(audio: &DecodedAudio) -> Result<Cow<'_, [f32]>> {
    let channels = usize::from(audio.channels);
    if !matches!(channels, 1 | 2) {
        return Err(Error::unsupported(format!(
            "Opus encoding requires 1 or 2 channels, got {channels}"
        )));
    }
    if !SAMPLE_RATES.contains(&audio.sample_rate) {
        return Err(Error::invalid_format(format!(
            "invalid Opus input sample rate {} Hz",
            audio.sample_rate
        )));
    }
    if !audio.samples.len().is_multiple_of(channels) {
        return Err(Error::invalid_format(
            "audio sample buffer is not aligned to channel count",
        ));
    }

    let frames = audio.samples.len() / channels;
    let out_frames =
        (frames as u128 * u128::from(OPUS_SAMPLE_RATE)).div_ceil(u128::from(audio.sample_rate));
    let samples = out_frames * channels as u128;
    if samples > MAX_DECODED_SAMPLES as u128 {
        return Err(Error::limit(
            "resampled audio samples",
            MAX_DECODED_SAMPLES as u64,
            u64::try_from(samples).unwrap_or(u64::MAX),
        ));
    }
    if frames == 0 || audio.sample_rate == OPUS_SAMPLE_RATE {
        return Ok(Cow::Borrowed(&audio.samples));
    }

    let input = InterleavedSlice::new(&audio.samples, channels, frames)
        .map_err(|err| Error::invalid_format(err.to_string()))?;
    let mut resampler = Async::<f32>::new_sinc(
        f64::from(OPUS_SAMPLE_RATE) / f64::from(audio.sample_rate),
        1.0,
        &SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris)
            .interpolation(SincInterpolationType::Linear)
            .oversampling_factor(64),
        256,
        channels,
        FixedAsync::Input,
    )
    .map_err(|err| Error::invalid_format(err.to_string()))?;
    let mut output = resampler
        .process_all(&input, frames, None)
        .map_err(|err| Error::invalid_format(err.to_string()))?
        .take_data();

    // Rubato rounds up a floating-point ratio. At 44.1 kHz, 147 frames can yield 161 instead of 160.
    output.truncate(samples as usize);
    for sample in &mut output {
        *sample = sample.clamp(-1.0, 1.0);
    }
    Ok(Cow::Owned(output))
}

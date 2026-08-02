//! Full-frame replacement keeps transparency and blank frames identical across codecs.
use std::{borrow::Cow, collections::HashMap};

use gif::{DisposalMethod, Repeat};

use crate::{BitmapFormat, Error, RenderFormat, Result, RgbaImage, encode_bitmap};

// Bound the work for untrusted clips even when each individual frame is small.
const MAX_ANIMATION_PIXELS: u64 = 1 << 30;

pub(crate) fn encode_animation(
    format: RenderFormat,
    width: u32,
    height: u32,
    fps: f32,
    frames: impl ExactSizeIterator<Item = Result<RgbaImage>>,
) -> Result<Vec<u8>> {
    let count = u32::try_from(frames.len())
        .map_err(|_| Error::invalid_format("animation frame count overflow"))?;
    if count == 0 {
        return Err(Error::invalid_format("animation clip has no frames"));
    }
    let pixels = u64::from(count) * u64::from(width) * u64::from(height);
    if pixels > MAX_ANIMATION_PIXELS {
        return Err(Error::limit(
            "animation pixels",
            MAX_ANIMATION_PIXELS,
            pixels,
        ));
    }
    let ms = 1000. / f64::from(fps);
    if !(1.0..=f64::from(u16::MAX)).contains(&ms) {
        return Err(Error::invalid_format("invalid animation frame rate"));
    }
    // Round cumulative timestamps rather than periods so 30 fps sums to 1 s (1000 ms or 100 cs).
    let delay = |i: usize, ticks_per_sec: f64| {
        let period = ticks_per_sec / f64::from(fps);
        let at = |index: usize| (index as f64 * period).round() as u64;
        (at(i + 1) - at(i)) as u16
    };
    let mut out = Vec::new();
    match format {
        RenderFormat::Png => {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_animated(count, 0)?;
            encoder.set_blend_op(png::BlendOp::Source)?;
            let mut writer = encoder.write_header()?;
            for (i, frame) in frames.enumerate() {
                if fps.fract() == 0. {
                    writer.set_frame_delay(1, fps as u16)?;
                } else {
                    writer.set_frame_delay(delay(i, 1000.), 1000)?;
                }
                writer.write_image_data(&frame?)?;
            }
            writer.finish()?;
        }
        RenderFormat::WebP => {
            // image-webp encodes lossless frames. Wrap their VP8L chunks in one
            // animated RIFF container (RFC 9649).
            out.extend_from_slice(b"RIFF\0\0\0\0WEBP");
            let w = (width - 1).to_le_bytes();
            let h = (height - 1).to_le_bytes();
            out.extend_from_slice(b"VP8X");
            out.extend_from_slice(&10u32.to_le_bytes());
            out.extend_from_slice(&[0x12, 0, 0, 0]); // alpha + animation
            out.extend_from_slice(&w[..3]);
            out.extend_from_slice(&h[..3]);
            out.extend_from_slice(b"ANIM");
            out.extend_from_slice(&6u32.to_le_bytes());
            out.extend_from_slice(&[0; 6]); // transparent background, loop forever
            for (i, frame) in frames.enumerate() {
                let webp = encode_bitmap(&frame?, BitmapFormat::WebP)?;
                let chunk = webp
                    .get(12..)
                    .filter(|data| data.starts_with(b"VP8L"))
                    .ok_or_else(|| Error::invalid_format("expected lossless WebP frame"))?;
                out.extend_from_slice(b"ANMF");
                out.extend_from_slice(&(16 + chunk.len() as u32).to_le_bytes());
                out.extend_from_slice(&[0; 6]); // top left
                out.extend_from_slice(&w[..3]);
                out.extend_from_slice(&h[..3]);
                out.extend_from_slice(&delay(i, 1000.).to_le_bytes());
                out.extend_from_slice(&[0, 2]); // duration high byte, no blending
                out.extend_from_slice(chunk);
            }
            let size = u32::try_from(out.len() - 8)
                .map_err(|_| Error::invalid_format("WebP animation exceeds RIFF size limit"))?;
            out[4..8].copy_from_slice(&size.to_le_bytes());
        }
        RenderFormat::Gif => {
            // Unbelievable that we still have to ship 1989 GIF89a (256 colors, 1-bit alpha,
            // 10 ms ticks): major IM clients STILL haven't rolled out decent animated WebP
            // support, let alone APNG.
            let w = u16::try_from(width)
                .map_err(|_| Error::invalid_format("GIF dimensions exceed 65535"))?;
            let h = u16::try_from(height)
                .map_err(|_| Error::invalid_format("GIF dimensions exceed 65535"))?;
            let mut encoder = gif::Encoder::new(&mut out, w, h, &[])?;
            encoder.set_repeat(Repeat::Infinite)?;
            for (i, frame) in frames.enumerate() {
                // Browsers and IM clients clamp < 20 ms GIF delays to 100 ms, so floor at 2 cs.
                let ticks = delay(i, 100.).max(2);
                encoder.write_frame(&gif_frame(w, h, &frame?, ticks))?;
            }
        }
    }
    Ok(out)
}

fn gif_frame(width: u16, height: u16, rgba: &RgbaImage, delay: u16) -> gif::Frame<'static> {
    let count = rgba.as_raw().len() / 4;
    let mut opaque = Vec::with_capacity(rgba.as_raw().len());
    let mut has_transparent = false;
    for px in rgba.pixels() {
        // GIF only has 1-bit transparency; snap soft antialiased fringes to clear.
        if px[3] >= 128 {
            opaque.extend_from_slice(&[px[0], px[1], px[2], 255]);
        } else {
            has_transparent = true;
        }
    }
    let mut frame = gif::Frame {
        width,
        height,
        delay,
        dispose: DisposalMethod::Background,
        ..gif::Frame::default()
    };
    if opaque.is_empty() {
        frame.palette = Some(vec![0, 0, 0]);
        frame.transparent = Some(0);
        frame.buffer = Cow::Owned(vec![0; count]);
        return frame;
    }
    // Quantize opaque pixels separately so NeuQuant never shares an index between transparent
    // margins and DST's black outlines, and never wastes training samples on empty padding.
    let max_opaque = if has_transparent { 255 } else { 256 };
    let mut exact = HashMap::<[u8; 3], u8>::new();
    let mut exact_palette = Vec::new();
    let mut fits_exact = true;
    for px in opaque.as_chunks::<4>().0 {
        let rgb = [px[0], px[1], px[2]];
        if !exact.contains_key(&rgb) {
            if exact.len() >= max_opaque {
                fits_exact = false;
                break;
            }
            exact.insert(rgb, exact.len() as u8);
            exact_palette.extend_from_slice(&rgb);
        }
    }
    let transparent = has_transparent.then_some(if fits_exact { exact.len() as u8 } else { 255 });
    let mut buffer = Vec::with_capacity(count);
    let mut palette = if fits_exact {
        for px in rgba.pixels() {
            buffer.push(if px[3] >= 128 {
                exact[&[px[0], px[1], px[2]]]
            } else {
                transparent.unwrap()
            });
        }
        exact_palette
    } else {
        let speed = if opaque.len() / 4 < 16_384 { 1 } else { 10 };
        let nq = color_quant::NeuQuant::new(speed, max_opaque, &opaque);
        for px in rgba.pixels() {
            buffer.push(if px[3] >= 128 {
                nq.index_of(&[px[0], px[1], px[2], 255]) as u8
            } else {
                255
            });
        }
        nq.color_map_rgb()
    };
    if has_transparent {
        palette.extend_from_slice(&[0, 0, 0]);
    }
    frame.palette = Some(palette);
    frame.transparent = transparent;
    frame.buffer = Cow::Owned(buffer);
    frame
}

impl From<png::EncodingError> for Error {
    fn from(e: png::EncodingError) -> Self {
        Self::invalid_format(format!("encode PNG: {e}"))
    }
}

impl From<gif::EncodingError> for Error {
    fn from(e: gif::EncodingError) -> Self {
        Self::invalid_format(format!("encode GIF: {e}"))
    }
}

#[test]
fn rejects_oversized_clips_before_rendering_frames() {
    let frames = (0..17).map(|_| panic!("must not render an oversized clip"));
    assert!(matches!(
        encode_animation(RenderFormat::Png, 8192, 8192, 30., frames),
        Err(Error::LimitExceeded { .. })
    ));
}

#[test]
fn gif_snaps_soft_alpha_fringes_and_floors_delay_for_im_clients() {
    use std::io::Cursor;

    use image::{AnimationDecoder, codecs::gif::GifDecoder};

    let img =
        RgbaImage::from_raw(3, 1, vec![255, 0, 0, 1, 255, 0, 0, 127, 0, 255, 0, 128]).unwrap();
    let gif = encode_animation(
        RenderFormat::Gif,
        3,
        1,
        60.,
        [Ok(img.clone()), Ok(img)].into_iter(),
    )
    .unwrap();
    let frames = GifDecoder::new(Cursor::new(gif))
        .unwrap()
        .into_frames()
        .collect_frames()
        .unwrap();
    assert_eq!(frames.len(), 2);
    for frame in &frames {
        let (n, d) = frame.delay().numer_denom_ms();
        assert!(f64::from(n) / f64::from(d) >= 20.0);
        assert_eq!(frame.buffer().get_pixel(0, 0).0, [0, 0, 0, 0]);
        assert_eq!(frame.buffer().get_pixel(1, 0).0, [0, 0, 0, 0]);
        assert_eq!(frame.buffer().get_pixel(2, 0).0, [0, 255, 0, 255]);
    }
}

#[test]
fn gif_quantization_keeps_black_outlines_opaque_with_sparse_transparency() {
    use std::io::Cursor;

    use image::{AnimationDecoder, Rgba, codecs::gif::GifDecoder};

    // >256 unique opaque colors + solid black outlines + only 4 transparent corner pixels
    // (the exact case where `gif::Frame::from_rgba_speed` punches holes in black outlines).
    let img = RgbaImage::from_fn(64, 64, |x, y| {
        if (x == 0 || x == 63) && (y == 0 || y == 63) {
            Rgba([0, 0, 0, 0])
        } else if x < 8 {
            Rgba([0, 0, 0, 255])
        } else {
            Rgba([(x * 4) as u8, (y * 4) as u8, ((x + y) * 2) as u8, 255])
        }
    });
    let gif = encode_animation(
        RenderFormat::Gif,
        64,
        64,
        30.,
        [Ok(img.clone())].into_iter(),
    )
    .unwrap();
    let decoded = GifDecoder::new(Cursor::new(gif))
        .unwrap()
        .into_frames()
        .collect_frames()
        .unwrap();
    let buf = decoded[0].buffer();
    for y in 0..64 {
        for x in 0..64 {
            let expected_transparent = (x == 0 || x == 63) && (y == 0 || y == 63);
            assert_eq!(
                buf.get_pixel(x, y)[3] == 0,
                expected_transparent,
                "alpha mismatch at ({x}, {y})"
            );
        }
    }
}

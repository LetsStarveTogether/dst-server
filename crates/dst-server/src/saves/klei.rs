//! Klei persistent-string container codec (`plain`, `KLEI     1 `, and `KLEI     1D` base64+zlib).

use std::{
    borrow::Cow,
    io::{self, Read, Write},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD, write::EncoderWriter};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use serde::{Deserialize, Serialize};

const KLEI_1_PREFIX: &[u8] = b"KLEI     1 ";
const KLEI_1D_PREFIX: &[u8] = b"KLEI     1D";
const KLEI_ZLIB_HEADER_LEN: usize = 16;

/// Container framing used by Klei persistent strings (`shardindex`, `modindex`, `profile`, saves).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KleiEncoding {
    #[serde(rename = "plain")]
    Plain,
    #[serde(rename = "klei_1")]
    Klei1,
    #[serde(rename = "klei_1d")]
    Klei1D,
}

/// Decoded payload alongside the detected Klei container framing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedKlei {
    pub encoding: KleiEncoding,
    pub payload: Vec<u8>,
}

impl KleiEncoding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Klei1 => "klei_1",
            Self::Klei1D => "klei_1d",
        }
    }
}

/// Decompress one Klei 16-byte framed zlib blob (`ver=1, hdr>=16, raw_len, comp_len, zlib`) into
/// `out`, enforcing `max_raw` against zip bombs and verifying exact output length.
pub(crate) fn decompress_klei_zlib(
    blob: &[u8],
    max_raw: usize,
    label: &str,
    may_grow: bool,
    out: &mut impl Write,
) -> Result<()> {
    // Validate each complete field before treating a short header as a write in progress.
    let mut words = blob
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&word| u32::from_le_bytes(word) as usize);
    let mut field = || {
        words.next().ok_or_else(|| {
            let prefix = &blob[..blob.len().min(4)];
            let kind = if may_grow && !prefix.is_empty() && 1u32.to_le_bytes().starts_with(prefix) {
                io::ErrorKind::UnexpectedEof
            } else {
                io::ErrorKind::InvalidData
            };
            io::Error::new(kind, format!("truncated {label} compression header"))
        })
    };
    let version = field()?;
    ensure!(version == 1, "unsupported {label} zlib version {version}");
    let header_size = field()?;
    ensure!(
        header_size >= KLEI_ZLIB_HEADER_LEN && header_size <= blob.len().max(KLEI_ZLIB_HEADER_LEN),
        "invalid {label} header size {header_size}"
    );
    let raw_len = field()?;
    ensure!(
        raw_len <= max_raw,
        "{label} uncompressed payload ({raw_len} bytes) exceeds limit ({max_raw})"
    );
    let comp_len = field()?;
    let stream = &blob[header_size..];
    ensure!(
        (stream.len() == comp_len || may_grow && stream.len() < comp_len)
            && comp_len <= dst_worldgen::MAX_SAVE_BYTES,
        "invalid {label} compressed size"
    );
    let mut decoder = ZlibDecoder::new(stream);
    // Only a short frame whose zlib stream still needs input can be in progress.
    let written = io::copy(&mut (&mut decoder).take(raw_len as u64 + 1), out)
        .map_err(|error| {
            if stream.len() == comp_len && error.kind() == io::ErrorKind::UnexpectedEof {
                io::Error::new(io::ErrorKind::InvalidData, error)
            } else {
                error
            }
        })
        .with_context(|| format!("decompress {label} zlib stream"))?;
    ensure!(
        decoder.total_in() == comp_len as u64,
        "{label} compressed size disagrees with header"
    );
    ensure!(
        written == raw_len as u64,
        "{label} decompressed size ({written}) disagrees with header ({raw_len})"
    );
    Ok(())
}

fn decode_compressed(encoded: &[u8], limit: usize) -> Result<Vec<u8>> {
    ensure!(
        encoded.len() <= limit.div_ceil(3) * 4 + 64,
        "KLEI 1D base64 payload exceeds save limit"
    );
    // A write can stop within a quartet. An aligned, padded frame is final.
    let (groups, tail) = encoded.as_chunks::<4>();
    let groups = groups.as_flattened();
    let mut compressed = STANDARD
        .decode(groups)
        .context("invalid base64 in KLEI 1D payload")?;
    ensure!(
        tail.is_empty() || !groups.ends_with(b"="),
        "data after KLEI 1D padding"
    );
    let missing_pad = if let [a, b, b'='] = *tail {
        STANDARD.decode_vec([a, b, b'=', b'='], &mut compressed)?;
        true
    } else {
        ensure!(
            tail.iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')),
            "invalid base64 in KLEI 1D payload"
        );
        false
    };
    let mut payload = Vec::new();
    decompress_klei_zlib(
        &compressed,
        limit,
        "KLEI 1D",
        !encoded.ends_with(b"="),
        &mut payload,
    )?;
    if missing_pad {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "missing KLEI 1D padding").into());
    }
    ensure!(tail.is_empty(), "trailing base64 in KLEI 1D payload");
    Ok(payload)
}

/// Unwrap `KLEI     1D` (base64 + zlib) or `KLEI     1 ` headers into raw UTF-8/Lua bytes.
/// Plain inputs pass through unchanged. Enforces `dst_worldgen::MAX_SAVE_BYTES` against zip bombs.
pub fn decode_klei(bytes: &[u8]) -> crate::Result<DecodedKlei> {
    let (encoding, payload) = decode(bytes)?;
    Ok(DecodedKlei {
        encoding,
        payload: payload.into_owned(),
    })
}

pub(crate) fn payload(bytes: &[u8]) -> Result<Cow<'_, [u8]>> {
    Ok(decode(bytes)?.1)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<(KleiEncoding, Cow<'_, [u8]>)> {
    decode_bounded(bytes, dst_worldgen::MAX_SAVE_BYTES)
}

pub(crate) fn decode_bounded(bytes: &[u8], limit: usize) -> Result<(KleiEncoding, Cow<'_, [u8]>)> {
    let (encoding, data) = if let Some([b' ' | b'\t', header @ ..]) = bytes.strip_prefix(b"KLEI") {
        let mut header = header;
        while let [b' ' | b'\t', rest @ ..] = header {
            header = rest;
        }
        match header {
            [b'1', b' ' | b'\t', rest @ ..] => (KleiEncoding::Klei1, rest),
            [b'1', b'D', rest @ ..] => {
                let encoded = rest.trim_ascii_end().trim_suffix(&[0]).trim_ascii();
                let payload = decode_compressed(encoded, limit)?;
                return Ok((KleiEncoding::Klei1D, Cow::Owned(payload)));
            }
            _ => (KleiEncoding::Plain, bytes),
        }
    } else {
        (KleiEncoding::Plain, bytes)
    };
    ensure!(data.len() <= limit, "payload exceeds save byte limit");
    Ok((encoding, Cow::Borrowed(data)))
}

/// Wrap raw bytes in the requested Klei container framing.
pub fn encode_klei(payload: &[u8], encoding: KleiEncoding) -> crate::Result<Vec<u8>> {
    Ok(encode_bounded(
        payload,
        encoding,
        dst_worldgen::MAX_SAVE_BYTES,
    )?)
}

fn encode_bounded(payload: &[u8], encoding: KleiEncoding, limit: usize) -> Result<Vec<u8>> {
    ensure!(payload.len() <= limit, "payload exceeds save byte limit");
    match encoding {
        KleiEncoding::Plain => Ok(payload.to_vec()),
        KleiEncoding::Klei1 => Ok([KLEI_1_PREFIX, payload].concat()),
        KleiEncoding::Klei1D => {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(payload)?;
            let compressed = encoder.finish()?;
            ensure!(
                compressed.len() <= limit,
                "KLEI 1D compressed payload exceeds save byte limit"
            );
            let header = [
                1,
                KLEI_ZLIB_HEADER_LEN as u32,
                payload.len() as u32,
                compressed.len() as u32,
            ]
            .map(u32::to_le_bytes);
            let size = base64::encoded_len(KLEI_ZLIB_HEADER_LEN + compressed.len(), true)
                .context("KLEI 1D encoded size overflow")?;
            let mut out = Vec::with_capacity(KLEI_1D_PREFIX.len() + size);
            out.extend_from_slice(KLEI_1D_PREFIX);
            let mut encoded = EncoderWriter::new(out, &STANDARD);
            encoded.write_all(header.as_flattened())?;
            encoded.write_all(&compressed)?;
            Ok(encoded.finish()?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_plain_klei1_and_klei1d() {
        let src = br#"return {known_api_version=10,enabled=true}"#;
        for enc in [
            KleiEncoding::Plain,
            KleiEncoding::Klei1,
            KleiEncoding::Klei1D,
        ] {
            let wrapped = encode_klei(src, enc).unwrap();
            let decoded = decode_klei(&wrapped).unwrap();
            assert_eq!(decoded.encoding, enc);
            assert_eq!(decoded.payload, src);
        }
    }

    #[test]
    fn klei1d_checks_both_raw_and_compressed_sizes() -> Result<()> {
        let raw = [b'a'; 64];
        let wrapped = encode_bounded(&raw, KleiEncoding::Klei1D, raw.len())?;
        assert_eq!(decode_bounded(&wrapped, raw.len())?.1.as_ref(), raw);
        assert!(encode_bounded(&raw, KleiEncoding::Klei1D, raw.len() - 1).is_err());
        let error = encode_bounded(b"x", KleiEncoding::Klei1D, 1).unwrap_err();
        assert!(error.to_string().contains("compressed payload exceeds"));
        Ok(())
    }

    #[test]
    fn corrupt_klei1d_frames_cannot_trigger_snapshot_fallback() -> Result<()> {
        let rejected =
            |bytes: &[u8]| crate::saves::snapshot::parse_complete(bytes, |_, _| Ok(())).is_err();
        assert!(rejected(b"KLEI     1D!"));
        assert!(rejected(KLEI_1D_PREFIX));
        let wrapped = encode_klei(b"return {}", KleiEncoding::Klei1D)?;
        let padded = encode_klei(b"return {} ", KleiEncoding::Klei1D)?;
        for end in padded.len() - 3..padded.len() {
            assert!(
                crate::saves::snapshot::parse_complete(&padded[..end], |_, _| Ok(()))?.is_none()
            );
        }
        let mut invalid_tail = wrapped[..wrapped.len() - 4].to_vec();
        invalid_tail.push(b'!');
        assert!(rejected(&invalid_tail));
        let mut frame = STANDARD.decode(&wrapped[KLEI_1D_PREFIX.len()..])?;
        let check = |frame: &[u8]| {
            let data = [KLEI_1D_PREFIX, STANDARD.encode(frame).as_bytes()].concat();
            assert!(rejected(&data));
        };
        check(&[0xff; 3]);
        check(&frame[..10]);
        for offset in [0, 4, 8, 12] {
            let mut bad = frame.clone();
            bad[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            check(&bad);
            if offset < 12 {
                check(&bad[..12]);
            }
        }
        // An explicitly padded, short stream cannot be fixed by appending bytes.
        check(&frame[..frame.len() - 1]);
        let length = (frame.len() - KLEI_ZLIB_HEADER_LEN) as u32;
        for size in [length - 1, length + 1] {
            frame[12..16].copy_from_slice(&size.to_le_bytes());
            check(&frame);
        }
        frame[12..16].copy_from_slice(&length.to_le_bytes());
        *frame.last_mut().unwrap() ^= 1;
        check(&frame);
        frame.pop();
        let length = (frame.len() - KLEI_ZLIB_HEADER_LEN) as u32;
        frame[12..16].copy_from_slice(&length.to_le_bytes());
        check(&frame);
        Ok(())
    }
}

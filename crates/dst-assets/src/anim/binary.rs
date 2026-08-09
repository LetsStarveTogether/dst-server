//! Binary `BILD` v6, `ANIM` v4, and animation ZIP readers.

use std::{borrow::Cow, collections::HashMap, io::Cursor};

use zip::ZipArchive;

use crate::{
    Error, Result, RgbaImage,
    io::{MAX_ENTRY_BYTES, MAX_ZIP_ENTRIES, open_zip_bytes, read_zip_entry, take_array},
    ktex::{AlphaMode, Ktex, KtexDecodeOptions},
};

const MAX_ANIM_VERTS: usize = 512_000;
const MAX_ANIM_FRAMES: usize = 65_536;
const MAX_ANIM_ELEMENTS: usize = 1_048_576;
const MAX_ANIM_ATLAS_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ANIM_CLIPS: usize = 16_384;

#[derive(Debug, Clone)]
pub(super) struct BuildFrame {
    pub(super) frame_num: u32,
    pub(super) duration: u32,
    pub(super) vb_start: usize,
    pub(super) num_verts: usize,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct BuildVertex {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) u: f32,
    pub(super) v: f32,
    pub(super) atlas_index: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct BuildData {
    pub(super) name: String,
    pub(super) atlases: Vec<String>,
    pub(super) textures: Vec<RgbaImage>,
    pub(super) symbols: HashMap<u32, Vec<BuildFrame>>,
    pub(super) vertices: Vec<BuildVertex>,
    pub(super) hash_names: HashMap<u32, String>,
}

impl BuildData {
    pub(crate) fn has_symbol(&self, name: &str) -> bool {
        self.symbols.contains_key(&crate::anim::smallhash(name))
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct AnimElement {
    pub(super) symbol_hash: u32,
    pub(super) frame_num: u32,
    pub(super) folder_hash: u32,
    pub(super) m_a: f32,
    pub(super) m_b: f32,
    pub(super) m_c: f32,
    pub(super) m_d: f32,
    pub(super) m_tx: f32,
    pub(super) m_ty: f32,
}

#[derive(Debug, Clone)]
pub(super) struct AnimFrame {
    pub(super) elements: Vec<AnimElement>,
}

#[derive(Debug, Clone)]
pub(super) struct AnimClip {
    pub(super) name: String,
    pub(super) facing_mask: u8,
    pub(super) root_hash: u32,
    pub(super) fps: f32,
    pub(super) frames: Vec<AnimFrame>,
}

#[derive(Debug, Clone)]
pub(crate) struct AnimData {
    pub(super) clips: Vec<AnimClip>,
    pub(super) hash_names: HashMap<u32, String>,
}

impl AnimData {
    pub(crate) fn has_clip(&self, bank: Option<&str>, name: Option<&str>) -> bool {
        self.matching(bank.map(crate::anim::smallhash), name)
            .next()
            .is_some()
    }

    pub(super) fn matching(
        &self,
        bank: Option<u32>,
        name: Option<&str>,
    ) -> impl Iterator<Item = &AnimClip> {
        self.clips.iter().filter(move |clip| {
            bank.is_none_or(|hash| hash == clip.root_hash)
                && name.is_none_or(|s| clip.name.eq_ignore_ascii_case(s))
        })
    }
}

pub(super) struct AnimZip<T> {
    archive: ZipArchive<Cursor<T>>,
    build_entry: Option<String>,
    anim_entry: Option<String>,
    tex_entries: Vec<(String, String)>,
}

fn is_zip_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06")
}

/// Decode Klei's 8-byte XOR+permutation obfuscation on `.dyn` texture packs.
/// Leaves the trailing `1..=8` bytes untouched (`off + 8 < len`).
fn decode_dyn_blocks(bytes: &mut [u8]) {
    let Some((_, body)) = bytes.split_last_mut() else {
        return;
    };
    for block in body.as_chunks_mut::<8>().0 {
        let [b0, b1, b2, b3, b4, b5, b6, b7] = *block;
        *block = [
            b5 ^ 0x8d,
            b3 ^ 0x8e,
            b6 ^ 0x8f,
            b7 ^ 0x90,
            b4 ^ 0x91,
            b2 ^ 0x92,
            b0 ^ 0x93,
            b1 ^ 0x94,
        ];
    }
}

fn decode_dyn_zip(raw: Cow<'_, [u8]>) -> Result<Cow<'_, [u8]>> {
    if raw.len() as u64 > MAX_ENTRY_BYTES {
        return Err(Error::limit(
            "dyn texture pack",
            MAX_ENTRY_BYTES,
            raw.len() as u64,
        ));
    }
    if is_zip_magic(&raw) {
        return Ok(raw);
    }
    if raw.len() <= 8 {
        return Err(Error::invalid_format("invalid .dyn texture pack"));
    }
    let decoded_magic = [raw[5] ^ 0x8d, raw[3] ^ 0x8e, raw[6] ^ 0x8f, raw[7] ^ 0x90];
    if !is_zip_magic(&decoded_magic) {
        return Err(Error::invalid_format("invalid .dyn texture pack"));
    }
    let mut buf = raw.into_owned();
    decode_dyn_blocks(&mut buf);
    Ok(Cow::Owned(buf))
}

impl<'a> AnimZip<Cow<'a, [u8]>> {
    pub(super) fn open_dyn(raw: Cow<'a, [u8]>) -> Result<Self> {
        Self::open(decode_dyn_zip(raw)?)
    }
}

impl<T: AsRef<[u8]>> AnimZip<T> {
    pub(super) fn open(bytes: T) -> Result<Self> {
        let archive = open_zip_bytes(bytes, MAX_ZIP_ENTRIES)?;
        let mut build_entry = None;
        let mut anim_entry = None;
        let mut tex_entries = Vec::new();
        for i in 0..archive.len() {
            let entry = archive
                .by_index_data(i)
                .map_err(|err| Error::invalid_format(format!("read ZIP entry index {i}: {err}")))?;
            let name = entry
                .name()
                .map_err(|err| Error::invalid_format(format!("invalid ZIP entry name: {err}")))?
                .into_owned();
            let lower = name.to_ascii_lowercase();
            if lower == "build.bin" {
                build_entry = Some(name);
            } else if lower == "anim.bin" {
                anim_entry = Some(name);
            } else if lower.ends_with(".tex") {
                tex_entries.push((lower, name));
            }
        }
        Ok(Self {
            archive,
            build_entry,
            anim_entry,
            tex_entries,
        })
    }

    pub(super) fn build(&mut self) -> Result<Option<BuildData>> {
        let Some(name) = &self.build_entry else {
            return Ok(None);
        };
        let raw = read_zip_entry(&mut self.archive, name, MAX_ENTRY_BYTES)?;
        parse_build_bin(&raw).map(Some)
    }

    pub(super) fn animation(&mut self) -> Result<Option<AnimData>> {
        let Some(name) = &self.anim_entry else {
            return Ok(None);
        };
        let raw = read_zip_entry(&mut self.archive, name, MAX_ENTRY_BYTES)?;
        parse_anim_bin(&raw).map(Some)
    }

    fn read_texture(&mut self, atlas: &str) -> Result<Option<Vec<u8>>> {
        let key = atlas.to_ascii_lowercase();
        self.tex_entries
            .iter()
            .find(|(lower, _)| {
                *lower == key || lower.strip_suffix(&key).is_some_and(|p| p.ends_with('/'))
            })
            .map(|(_, name)| read_zip_entry(&mut self.archive, name, MAX_ENTRY_BYTES))
            .transpose()
    }

    pub(super) fn load_textures<'a>(
        &mut self,
        build: &mut BuildData,
        read_external: impl FnOnce() -> Result<Option<Cow<'a, [u8]>>>,
    ) -> Result<()> {
        let mut read_external = Some(read_external);
        let mut external = None;
        let decode_opts = KtexDecodeOptions {
            alpha: AlphaMode::Premultiplied,
            ..Default::default()
        };
        let mut total_atlas_bytes = 0u64;
        for name in &build.atlases {
            let raw = if let Some(raw) = self.read_texture(name)? {
                raw
            } else {
                let missing = || Error::not_found(format!("build atlas texture {name:?}"));
                let zip = match &mut external {
                    Some(zip) => zip,
                    None => {
                        let bytes = read_external
                            .take()
                            .expect("external texture loader runs once")(
                        )?
                        .ok_or_else(missing)?;
                        external.insert(AnimZip::open_dyn(bytes)?)
                    }
                };
                zip.read_texture(name)?.ok_or_else(missing)?
            };
            let texture = Ktex::parse(&raw)?;
            let level = &texture.header.mipmaps[0];
            let decoded = u64::from(level.width) * u64::from(level.height) * 4;
            total_atlas_bytes += decoded.max(raw.len() as u64);
            if total_atlas_bytes > MAX_ANIM_ATLAS_BYTES {
                return Err(Error::limit(
                    "animation atlas bytes",
                    MAX_ANIM_ATLAS_BYTES,
                    total_atlas_bytes,
                ));
            }
            build.textures.push(texture.decode(&decode_opts)?);
        }
        Ok(())
    }
}

/// Fast header-only scanner returning `(root_bank_hash, clip_name_lower)` pairs in an anim ZIP
/// without decoding `.tex` atlases, `build.bin`, or per-frame element matrices.
pub(crate) fn scan_anim_zip_clips(bytes: &[u8]) -> Result<Vec<(u32, String)>> {
    let mut zip = AnimZip::open(bytes)?;
    let Some(name) = zip.anim_entry else {
        return Ok(Vec::new());
    };
    let raw = read_zip_entry(&mut zip.archive, &name, MAX_ENTRY_BYTES)?;
    let mut r = BinReader::new(&raw);
    let num_anims = read_anim_header(&mut r)?;
    let mut out = Vec::with_capacity(r.bounded_cap(num_anims, 17));
    for _ in 0..num_anims {
        let mut clip_name = r.read_str()?;
        let _facing = r.read_u8()?;
        let root_hash = r.read_u32()?;
        let _fps = r.read_f32()?;
        let num_frames = r.read_u32()? as usize;
        if num_frames > MAX_ANIM_FRAMES {
            return Ok(out);
        }
        for _ in 0..num_frames {
            let _ = r.read_bytes(16)?;
            let num_events = r.read_u32()? as usize;
            let _ = r.read_bytes(num_events.saturating_mul(4))?;
            let num_elements = r.read_u32()? as usize;
            let _ = r.read_bytes(num_elements.saturating_mul(40))?;
        }
        clip_name.make_ascii_lowercase();
        out.push((root_hash, clip_name));
    }
    Ok(out)
}

struct BinReader<'a> {
    rest: &'a [u8],
}

impl<'a> BinReader<'a> {
    fn new(rest: &'a [u8]) -> Self {
        Self { rest }
    }

    fn bounded_cap(&self, count: usize, min_record_bytes: usize) -> usize {
        count.min(self.rest.len() / min_record_bytes.max(1))
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        self.rest.split_off(..n).ok_or_else(Self::eof)
    }

    fn eof() -> Error {
        Error::invalid_format("unexpected EOF in animation binary")
    }

    fn read_u8(&mut self) -> Result<u8> {
        self.rest.split_off_first().copied().ok_or_else(Self::eof)
    }

    fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_word()?))
    }

    fn read_word(&mut self) -> Result<[u8; 4]> {
        take_array(&mut self.rest).ok_or_else(Self::eof)
    }

    fn read_f32(&mut self) -> Result<f32> {
        let val = f32::from_le_bytes(self.read_word()?);
        if !val.is_finite() {
            return Err(Error::invalid_format(
                "non-finite float in animation binary",
            ));
        }
        Ok(val)
    }

    fn read_str(&mut self) -> Result<String> {
        let len = self.read_u32()? as usize;
        if len > 4096 {
            return Err(Error::limit("binary string", 4096, len as u64));
        }
        let raw = self.read_bytes(len)?;
        String::from_utf8(raw.to_vec())
            .map_err(|_| Error::invalid_format("non-UTF-8 string in animation binary"))
    }

    fn read_hash_table(&mut self) -> Result<HashMap<u32, String>> {
        if self.rest.len() < 4 {
            return Ok(HashMap::new());
        }
        let count = self.read_u32()? as usize;
        if count > 100_000 {
            return Err(Error::limit("hash table entries", 100_000, count as u64));
        }
        let mut map = HashMap::with_capacity(self.bounded_cap(count, 8));
        for _ in 0..count {
            let hash = self.read_u32()?;
            let name = self.read_str()?;
            map.insert(hash, name);
        }
        Ok(map)
    }
}

fn read_anim_header(r: &mut BinReader<'_>) -> Result<usize> {
    if r.read_bytes(4)? != b"ANIM" {
        return Err(Error::invalid_format("missing ANIM magic header"));
    }
    let version = i32::from_le_bytes(r.read_word()?);
    if version != 4 {
        return Err(Error::unsupported(format!(
            "ANIM version {version} (expected 4)"
        )));
    }
    let _ = r.read_bytes(12)?; // total_elements, total_frames, total_events
    let num_anims = r.read_u32()? as usize;
    if num_anims > MAX_ANIM_CLIPS {
        return Err(Error::limit(
            "animation clips",
            MAX_ANIM_CLIPS as u64,
            num_anims as u64,
        ));
    }
    Ok(num_anims)
}

/// Parse a Klei `BILD` v6 `build.bin` binary.
fn parse_build_bin(bytes: &[u8]) -> Result<BuildData> {
    let mut r = BinReader::new(bytes);
    if r.read_bytes(4)? != b"BILD" {
        return Err(Error::invalid_format("missing BILD magic header"));
    }
    let version = i32::from_le_bytes(r.read_word()?);
    if version != 6 {
        return Err(Error::unsupported(format!(
            "BILD version {version} (expected 6)"
        )));
    }
    let num_symbols = r.read_u32()? as usize;
    let _num_frames = r.read_u32()?;
    let name = r.read_str()?;
    let num_atlases = r.read_u32()? as usize;
    if num_atlases > 256 {
        return Err(Error::limit("build atlases", 256, num_atlases as u64));
    }
    let mut atlases = Vec::with_capacity(r.bounded_cap(num_atlases, 4));
    for _ in 0..num_atlases {
        atlases.push(r.read_str()?);
    }
    if num_symbols > 100_000 {
        return Err(Error::limit("build symbols", 100_000, num_symbols as u64));
    }
    let mut symbols = HashMap::with_capacity(r.bounded_cap(num_symbols, 8));
    for _ in 0..num_symbols {
        let hash = r.read_u32()?;
        let n_frames = r.read_u32()? as usize;
        if n_frames > MAX_ANIM_FRAMES {
            return Err(Error::limit(
                "symbol frames",
                MAX_ANIM_FRAMES as u64,
                n_frames as u64,
            ));
        }
        let mut frames = Vec::with_capacity(r.bounded_cap(n_frames, 32));
        for _ in 0..n_frames {
            let frame_num = r.read_u32()?;
            let duration = r.read_u32()?;
            let _bx = r.read_f32()?;
            let _by = r.read_f32()?;
            let _bw = r.read_f32()?;
            let _bh = r.read_f32()?;
            let vb_start = r.read_u32()? as usize;
            let num_verts = r.read_u32()? as usize;
            frames.push(BuildFrame {
                frame_num,
                duration,
                vb_start,
                num_verts,
            });
        }
        symbols.insert(hash, frames);
    }

    let total_verts = r.read_u32()? as usize;
    if total_verts > MAX_ANIM_VERTS {
        return Err(Error::limit(
            "build vertices",
            MAX_ANIM_VERTS as u64,
            total_verts as u64,
        ));
    }
    let mut vertices = Vec::with_capacity(r.bounded_cap(total_verts, 24));
    for _ in 0..total_verts {
        let x = r.read_f32()?;
        let y = r.read_f32()?;
        let _z = r.read_f32()?;
        let u = r.read_f32()?;
        let v = r.read_f32()?;
        let w = r.read_f32()?;
        let atlas_index = w.round().max(0.0) as usize;
        vertices.push(BuildVertex {
            x,
            y,
            u,
            v,
            atlas_index,
        });
    }

    for frames in symbols.values() {
        for f in frames {
            if f.vb_start
                .checked_add(f.num_verts)
                .is_none_or(|end| end > vertices.len())
            {
                return Err(Error::invalid_format(
                    "BILD frame vertex range out of bounds",
                ));
            }
        }
    }

    let hash_names = r.read_hash_table()?;
    Ok(BuildData {
        name,
        atlases,
        textures: Vec::new(),
        symbols,
        vertices,
        hash_names,
    })
}

/// Parse a Klei `ANIM` v4 `anim.bin` binary.
fn parse_anim_bin(bytes: &[u8]) -> Result<AnimData> {
    let mut r = BinReader::new(bytes);
    let num_anims = read_anim_header(&mut r)?;
    let mut clips = Vec::with_capacity(r.bounded_cap(num_anims, 17));
    let mut elem_total = 0usize;
    for _ in 0..num_anims {
        let name = r.read_str()?;
        let facing_mask = r.read_u8()?;
        let root_hash = r.read_u32()?;
        let fps = r.read_f32()?;
        let num_frames = r.read_u32()? as usize;
        if num_frames > MAX_ANIM_FRAMES {
            return Err(Error::limit(
                "clip frames",
                MAX_ANIM_FRAMES as u64,
                num_frames as u64,
            ));
        }
        let mut frames = Vec::with_capacity(r.bounded_cap(num_frames, 24));
        for _ in 0..num_frames {
            let _x = r.read_f32()?;
            let _y = r.read_f32()?;
            let _w = r.read_f32()?;
            let _h = r.read_f32()?;
            let num_events = r.read_u32()? as usize;
            if num_events > 4096 {
                return Err(Error::limit("frame events", 4096, num_events as u64));
            }
            r.read_bytes(num_events * 4)?;
            let num_elements = r.read_u32()? as usize;
            elem_total = elem_total.saturating_add(num_elements);
            if elem_total > MAX_ANIM_ELEMENTS {
                return Err(Error::limit(
                    "animation elements",
                    MAX_ANIM_ELEMENTS as u64,
                    elem_total as u64,
                ));
            }
            let mut elements = Vec::with_capacity(r.bounded_cap(num_elements, 40));
            for _ in 0..num_elements {
                let symbol_hash = r.read_u32()?;
                let frame_num = r.read_u32()?;
                let folder_hash = r.read_u32()?;
                let m_a = r.read_f32()?;
                let m_b = r.read_f32()?;
                let m_c = r.read_f32()?;
                let m_d = r.read_f32()?;
                let m_tx = r.read_f32()?;
                let m_ty = r.read_f32()?;
                let _z = r.read_f32()?;
                elements.push(AnimElement {
                    symbol_hash,
                    frame_num,
                    folder_hash,
                    m_a,
                    m_b,
                    m_c,
                    m_d,
                    m_tx,
                    m_ty,
                });
            }
            frames.push(AnimFrame { elements });
        }
        clips.push(AnimClip {
            name,
            facing_mask,
            root_hash,
            fps,
            frames,
        });
    }
    let hash_names = r.read_hash_table()?;
    Ok(AnimData { clips, hash_names })
}

#[cfg(test)]
pub(crate) fn encode_dyn(zip: &[u8]) -> Vec<u8> {
    let mut out = zip.to_vec();
    if let Some((_, body)) = out.split_last_mut() {
        for block in body.as_chunks_mut::<8>().0 {
            let [p0, p1, p2, p3, p4, p5, p6, p7] = *block;
            *block = [
                p6 ^ 0x93,
                p7 ^ 0x94,
                p5 ^ 0x92,
                p1 ^ 0x8e,
                p4 ^ 0x91,
                p0 ^ 0x8d,
                p2 ^ 0x8f,
                p3 ^ 0x90,
            ];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::test_support::{make_solid_tex, zip};

    #[test]
    fn decodes_obfuscated_dyn_across_all_length_residues() {
        let tex = make_solid_tex([10, 20, 30, 255]);
        let mut seen = [false; 8];
        for pad in 0..8 {
            let mut payload = tex.clone();
            payload.resize(tex.len() + pad, pad as u8);
            let plain = zip(&[("atlas-0.tex", &payload)]);
            seen[plain.len() % 8] = true;
            let obfuscated = encode_dyn(&plain);
            assert_eq!(&obfuscated[..4], &[0x93, 0x94, 0x92, 0xc5]);
            let mut archive = AnimZip::open_dyn(Cow::Borrowed(&obfuscated)).unwrap();
            assert_eq!(
                archive.read_texture("atlas-0.tex").unwrap().as_deref(),
                Some(payload.as_slice())
            );
            let mut plain_archive = AnimZip::open_dyn(Cow::Borrowed(&plain)).unwrap();
            assert_eq!(
                plain_archive
                    .read_texture("atlas-0.tex")
                    .unwrap()
                    .as_deref(),
                Some(payload.as_slice())
            );
        }
        assert!(seen.iter().all(|&ok| ok));

        let empty = zip(&[]);
        assert_eq!(empty.len(), 22);
        assert!(AnimZip::open_dyn(Cow::Owned(encode_dyn(&empty))).is_ok());
    }

    #[test]
    fn rejects_invalid_and_corrupt_dyn_archives() {
        for bad in [&b""[..], b"unknown", b"12345678", b"NOT_A_DYN_ARCHIVE"] {
            assert!(matches!(
                AnimZip::open_dyn(Cow::Borrowed(bad)),
                Err(Error::InvalidFormat(_))
            ));
        }
        let mut damaged = encode_dyn(&zip(&[("atlas-0.tex", b"payload")]));
        let last = damaged.len() - 1;
        damaged[last] ^= 0xff;
        assert!(matches!(
            AnimZip::open_dyn(Cow::Owned(damaged)),
            Err(Error::InvalidFormat(_))
        ));
    }
}

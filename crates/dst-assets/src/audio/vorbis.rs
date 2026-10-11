//! FSB5 stores a setup packet's CRC32 in place of the Vorbis headers.

use super::SubsoundInfo;
use crate::{Error, Result};

// Hex words keep the shared packet prefixes compact in source and compile to plain bytes.
macro_rules! words {
    ($($word:literal),+ $(,)?) => {
        [$(u128::to_be_bytes($word)),+].as_flattened()
    };
}

struct Template<const BYTES: usize, const RESIDUES: usize> {
    prefix: &'static [u8],
    tail: [u8; BYTES],
    end_bits: [usize; RESIDUES],
}

impl<const BYTES: usize, const RESIDUES: usize> Template<BYTES, RESIDUES> {
    const fn block_sizes(&self) -> u8 {
        match RESIDUES {
            1 => 0x88, // 256-sample blocks only
            2 => 0xb8, // 256 and 2048 samples
            _ => panic!("unsupported FSB5 block layout"),
        }
    }

    const fn tail_with_ends(mut self, ends: [u16; RESIDUES]) -> [u8; BYTES] {
        // Each 24-bit residue_end starts at a bit offset within the tail, LSB first.
        let mut i = 0;
        while i < RESIDUES {
            let bit = self.end_bits[i];
            let shift = bit % 8;
            let (_, rest) = self.tail.split_at_mut(bit / 8);
            let field = rest.first_chunk_mut::<4>().unwrap();
            let word = u32::from_le_bytes(*field);
            assert!(word >> shift & 0xff_ffff == 0);
            *field = (word | ((ends[i] as u32) << shift)).to_le_bytes();
            i += 1;
        }
        self.tail
    }
}

struct Setup {
    crc32: u32,
    blocks: u8,
    parts: [&'static [u8]; 2],
}

// Only the short tail is specialized per CRC at compile time.
macro_rules! setup {
    ($crc:literal, $template:ident, $ends:expr) => {
        Setup {
            crc32: $crc,
            blocks: $template.block_sizes(),
            parts: [$template.prefix, &$template.tail_with_ends($ends)],
        }
    };
}

#[rustfmt::skip]
mod templates;

pub(super) fn extra_data(track: &SubsoundInfo) -> Result<Box<[u8]>> {
    let crc32 = track
        .vorbis_crc32
        .ok_or_else(|| Error::invalid_format("missing FSB5 Vorbis setup CRC32"))?;
    let index = templates::SETUPS
        .binary_search_by_key(&crc32, |setup| setup.crc32)
        .map_err(|_| {
            Error::unsupported(format!("unknown FSB5 Vorbis setup CRC32 0x{crc32:08x}"))
        })?;
    let setup = &templates::SETUPS[index];

    // Symphonia expects the identification packet followed directly by the setup packet.
    let mut id = [0; 30];
    id[..7].copy_from_slice(b"\x01vorbis");
    id[11] = track.channels as u8;
    id[12..16].copy_from_slice(&track.sample_rate.to_le_bytes());
    id[28] = setup.blocks;
    id[29] = 1;
    let [prefix, tail] = setup.parts;
    Ok([id.as_slice(), prefix, tail].concat().into_boxed_slice())
}

#[cfg(test)]
mod tests {
    use super::templates::SETUPS;

    #[test]
    fn setup_packets_are_sorted_and_match_their_fmod_keys() {
        assert_eq!(SETUPS.len(), 161);
        assert!(SETUPS.is_sorted_by(|a, b| a.crc32 < b.crc32));
        for setup in SETUPS {
            assert_eq!(crc32fast::hash(&setup.parts.concat()), setup.crc32);
        }
    }
}

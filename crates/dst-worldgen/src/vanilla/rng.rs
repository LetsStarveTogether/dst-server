use anyhow::{Result, ensure};

/// PCG XSH RR 64/32 stream used by the dedicated server's worldgen Lua VM.
#[derive(Clone)]
pub(super) struct WorldRng(u64);

impl WorldRng {
    const MULTIPLIER: u64 = 0x5851_f42d_4c95_7f2d;
    const INCREMENT: u64 = 0xb47c_7397_2972_b7b7;

    pub(super) fn seeded(seed: u32) -> Self {
        Self(
            (u64::from(seed) + Self::INCREMENT)
                .wrapping_mul(Self::MULTIPLIER)
                .wrapping_add(Self::INCREMENT),
        )
    }

    pub(super) fn for_world(seed: u32) -> Self {
        let mut rng = Self::seeded(seed);
        // SetWorldGenSeed discards the first draw after reseeding.
        rng.next_word();
        rng
    }

    pub(super) fn next_word(&mut self) -> u32 {
        let old = self.0;
        self.0 = old
            .wrapping_mul(Self::MULTIPLIER)
            .wrapping_add(Self::INCREMENT);
        let output = (((old >> 18) ^ old) >> 27) as u32;
        output.rotate_right((old >> 59) as u32)
    }

    pub(super) fn unit(&mut self) -> f64 {
        f64::from(self.next_word()) / f64::from(u32::MAX)
    }

    // Lua divides by UINT32_MAX, so even math.random(lo, hi) can return hi + 1.
    pub(super) fn offset(&mut self, span: usize) -> usize {
        (self.unit() * span as f64) as usize
    }

    // GetRandomItem and GetRandomKey keep the last entry visited by pairs.
    pub(super) fn pairs_index(&mut self, len: usize) -> usize {
        self.offset(len).min(len - 1)
    }

    pub(super) fn pick<T: Copy>(&mut self, items: &[T]) -> Option<T> {
        items.get(self.offset(items.len())).copied()
    }

    // shuffleArray can swap with the shuffled suffix, or with nil just past the array.
    // Only the prefix up to the first nil is visible to ipairs.
    pub(super) fn shuffle<'a, T>(&mut self, items: &'a mut [T]) -> &'a [T] {
        let mut len = items.len();
        for end in (2..=len).rev() {
            let pick = self.offset(end);
            if pick == len {
                len = end - 1;
            } else {
                items.swap(end - 1, pick);
            }
        }
        &items[..len]
    }

    pub(super) fn index(&mut self, len: usize) -> Result<usize> {
        let index = self.offset(len);
        ensure!(
            index < len,
            "worldgen chose position {} in a list of {len}",
            index + 1
        );
        Ok(index)
    }
}

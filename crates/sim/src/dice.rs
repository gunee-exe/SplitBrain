//! Randomness that belongs to *things*, not to a stream.
//!
//! Every random decision is a pure function of `(seed, purpose, stable identity)`. Drawing
//! from one shared generator would make each decision depend on every decision before it, so
//! deleting a single fault would reshuffle the rest of the run and shrinking would be
//! searching in the dark.

/// What a decision is about. The discriminants feed the hash: changing one changes every run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Purpose {
    /// Shape of a generated scenario.
    Generate = 1,
    /// Fate and latency of the n-th message on a directed link.
    Network = 2,
    /// Latency of a node's n-th fsync.
    Fsync = 3,
    /// Which unsynced bytes survive a crash.
    Crash = 4,
    /// Seed of a raft instance's election jitter, per boot.
    Raft = 5,
    /// A client's k-th operation.
    Operation = 6,
    /// Offset of a node's local clock.
    ClockPhase = 7,
    /// Whether and when the power fails again while a node recovers.
    Recovery = 8,
}

/// The outcome of hashing an identity. Derive as many independent values as needed with
/// [`Dice::sub`]; reading the same value twice returns the same answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64, purpose: Purpose) -> Self {
        Dice(finalize(seed)).sub(purpose as u64)
    }

    /// An independent value identified by `id` within this one.
    #[must_use]
    pub fn sub(self, id: u64) -> Self {
        Dice(finalize(
            self.0.rotate_left(23) ^ id.wrapping_mul(0x9e37_79b9_7f4a_7c15),
        ))
    }

    /// As [`Dice::sub`], keyed by a string such as a file name.
    #[must_use]
    pub fn sub_str(self, id: &str) -> Self {
        id.bytes()
            .fold(self.sub(id.len() as u64), |d, b| d.sub(u64::from(b)))
    }

    pub fn value(self) -> u64 {
        self.0
    }

    /// Uniform in `lo..=hi` (returns `lo` when the range is empty).
    pub fn between(self, lo: u64, hi: u64) -> u64 {
        if hi <= lo {
            return lo;
        }
        // Multiply-shift: no modulo bias worth caring about, and no division.
        let span = u128::from(hi - lo) + 1;
        lo + ((u128::from(self.0) * span) >> 64) as u64
    }

    /// True with probability `ppm` in a million.
    pub fn chance_ppm(self, ppm: u32) -> bool {
        self.between(0, 999_999) < u64::from(ppm)
    }

    pub fn percent(self, percent: u32) -> bool {
        self.chance_ppm(percent * 10_000)
    }

    pub fn pick<T: Copy>(self, items: &[T]) -> T {
        items[self.between(0, items.len() as u64 - 1) as usize]
    }
}

/// The splitmix64 finalizer: a cheap bijection with full avalanche.
pub(crate) fn finalize(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Rolling 64-bit fingerprint, used for the event stream and for log payloads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fingerprint(u64);

impl Fingerprint {
    pub fn mix(&mut self, word: u64) {
        let x = (self.0 ^ word).wrapping_mul(0xff51_afd7_ed55_8ccd);
        self.0 = x ^ (x >> 32);
    }

    pub fn mix_bytes(&mut self, bytes: &[u8]) {
        self.mix(bytes.len() as u64);
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.mix(u64::from_le_bytes(word));
        }
    }

    pub fn value(self) -> u64 {
        finalize(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decision_depends_only_on_its_identity() {
        let link = |n| Dice::new(7, Purpose::Network).sub(1).sub(2).sub(n);
        assert_eq!(link(5), link(5));
        assert_ne!(link(5), link(6));
        assert_ne!(link(5), Dice::new(8, Purpose::Network).sub(1).sub(2).sub(5));
        assert_ne!(
            Dice::new(7, Purpose::Fsync).sub(1),
            Dice::new(7, Purpose::Crash).sub(1)
        );
    }

    #[test]
    fn identity_order_matters() {
        let d = Dice::new(1, Purpose::Network);
        assert_ne!(d.sub(1).sub(2), d.sub(2).sub(1));
        assert_ne!(d.sub_str("ab"), d.sub_str("ba"));
    }

    #[test]
    fn ranges_are_inclusive_and_covered() {
        let d = Dice::new(3, Purpose::Generate);
        let mut seen = [0u32; 5];
        for i in 0..5_000 {
            seen[d.sub(i).between(2, 6) as usize - 2] += 1;
        }
        assert!(seen.iter().all(|&n| (800..1200).contains(&n)), "{seen:?}");
        assert_eq!(d.between(9, 9), 9);
        assert_eq!(d.between(9, 3), 9);
        assert!(d.between(0, u64::MAX) == d.value());
    }

    #[test]
    fn chances_are_calibrated() {
        let d = Dice::new(4, Purpose::Generate);
        let hits = (0..100_000)
            .filter(|&i| d.sub(i).chance_ppm(20_000))
            .count();
        assert!((1_800..2_200).contains(&hits), "{hits}");
        assert!(!d.chance_ppm(0));
        assert!(d.chance_ppm(1_000_000));
    }

    #[test]
    fn fingerprints_separate_lengths() {
        let of = |b: &[u8]| {
            let mut f = Fingerprint::default();
            f.mix_bytes(b);
            f.value()
        };
        assert_ne!(of(b"a"), of(b"a\0"));
        assert_ne!(of(b""), of(b"\0"));
        assert_eq!(of(b"raft raft raft"), of(b"raft raft raft"));
    }
}

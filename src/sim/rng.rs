//! Deterministic, dependency-free pseudo-random generator.
//!
//! We deliberately avoid the `rand` crate so that the byte-exact output is
//! guaranteed stable across platforms and toolchain versions. `SplitMix64` is
//! a well known, fast, fully specified generator: given the same seed it always
//! yields the same stream, which is a precondition for auditable replays.

/// A fully deterministic `SplitMix64` generator.
#[derive(Clone, Debug)]
pub struct DetRng {
    state: u64,
}

impl DetRng {
    /// Create a generator from a raw 64-bit seed.
    pub fn new(seed: u64) -> Self {
        // Mix the seed once so that closely spaced seeds (0, 1, 2, ...) still
        // produce well separated streams.
        Self {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// Advance the state and return the next 64-bit value.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniformly pick a value in `[0, bound)` using unbiased rejection sampling.
    /// `bound` must be non-zero.
    pub fn below(&mut self, bound: u32) -> u32 {
        debug_assert!(bound > 0);
        let bound = bound as u64;
        // Rejection sampling to remove modulo bias so the stream stays uniform
        // and, crucially, deterministic regardless of `bound`.
        let zone = u64::MAX - (u64::MAX % bound);
        loop {
            let v = self.next_u64();
            if v < zone {
                return (v % bound) as u32;
            }
        }
    }

    /// Return an integer in the inclusive range `[low, high]`.
    pub fn range_inclusive(&mut self, low: u32, high: u32) -> u32 {
        debug_assert!(high >= low);
        low + self.below(high - low + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_seed_same_stream() {
        let mut a = DetRng::new(42);
        let mut b = DetRng::new(42);
        for _ in 0..1000 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn different_seed_diverges() {
        let mut a = DetRng::new(1);
        let mut b = DetRng::new(2);
        assert_ne!(a.next_u64(), b.next_u64());
    }

    #[test]
    fn below_is_in_bounds() {
        let mut r = DetRng::new(7);
        for _ in 0..10_000 {
            assert!(r.below(10) < 10);
        }
    }
}

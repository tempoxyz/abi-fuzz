//! Mixed-distribution `Uint` generator: edges + fixtures + uniform-by-bit-width.
//!
//! Replicates the foundry `UintStrategy` distribution exactly:
//! * `edge_weight%`     — values within `±3` of `0` or the type max.
//! * `fixtures_weight%` — random pick from a caller-provided fixture set.
//! * `random_weight%`   — uniform over a uniformly-sampled bit width
//!   `[0, bits]` (this gives a 1/(bits+1) chance of any given magnitude class
//!   — log-uniform-ish without the cost of a true log distribution).
//!
//! The generator owns the bit-width and fixtures; sampling takes only an
//! `&mut dyn RngCore`, leaving worker-local seeding to the caller.

use alloy_primitives::U256;
use rand::{Rng, RngCore};

/// Default weight for edge-case sampling (out of 100).
pub(super) const DEFAULT_EDGE_WEIGHT: u32 = 10;
/// Default weight for fixture sampling (out of 100).
pub(super) const DEFAULT_FIXTURES_WEIGHT: u32 = 40;
/// Default weight for uniform random sampling (out of 100).
pub(super) const DEFAULT_RANDOM_WEIGHT: u32 = 50;

/// Mixed-distribution unsigned integer generator.
#[derive(Debug, Clone)]
pub struct UintGenerator {
    bits: usize,
    fixtures: Vec<U256>,
    edge_weight: u32,
    fixtures_weight: u32,
    random_weight: u32,
}

impl UintGenerator {
    /// Construct a generator for `Uint(bits)` with the given fixtures.
    ///
    /// `bits` must satisfy `8 <= bits <= 256`. Fixtures outside that range will
    /// still be returned verbatim — clamping is the caller's responsibility.
    pub fn new(bits: usize, fixtures: impl IntoIterator<Item = U256>) -> Self {
        Self {
            bits,
            fixtures: fixtures.into_iter().collect(),
            edge_weight: DEFAULT_EDGE_WEIGHT,
            fixtures_weight: DEFAULT_FIXTURES_WEIGHT,
            random_weight: DEFAULT_RANDOM_WEIGHT,
        }
    }

    /// Override the default edge / fixtures / random weights.
    pub fn with_weights(mut self, edge: u32, fixtures: u32, random: u32) -> Self {
        self.edge_weight = edge;
        self.fixtures_weight = fixtures;
        self.random_weight = random;
        self
    }

    /// Bit-width this generator was configured with.
    pub const fn bits(&self) -> usize {
        self.bits
    }

    /// Maximum representable value for the configured bit-width.
    pub fn type_max(&self) -> U256 {
        if self.bits < 256 {
            (U256::from(1) << self.bits) - U256::from(1)
        } else {
            U256::MAX
        }
    }

    /// Generate one value.
    pub fn next(&self, rng: &mut dyn RngCore) -> U256 {
        let total = self.edge_weight + self.fixtures_weight + self.random_weight;
        let bias = rng.random_range(0..total);
        if bias < self.edge_weight {
            self.edge(rng)
        } else if bias < self.edge_weight + self.fixtures_weight {
            self.fixture_or_random(rng)
        } else {
            self.random(rng)
        }
    }

    fn edge(&self, rng: &mut dyn RngCore) -> U256 {
        let is_min = rng.random::<bool>();
        let offset = U256::from(rng.random_range(0..4u32));
        if is_min {
            offset
        } else {
            self.type_max().saturating_sub(offset)
        }
    }

    fn fixture_or_random(&self, rng: &mut dyn RngCore) -> U256 {
        if self.fixtures.is_empty() {
            return self.random(rng);
        }
        let idx = rng.random_range(0..self.fixtures.len());
        self.fixtures[idx]
    }

    fn random(&self, rng: &mut dyn RngCore) -> U256 {
        // Uniform-over-bit-width. Picks a width `b ∈ [0, bits]` uniformly, then a
        // uniform value in `[0, 2^b)`. That yields the same magnitude classes the
        // legacy foundry strategy produced, including the b == 0 ⇒ value == 0 case.
        let b = rng.random_range(0..=self.bits);
        let mut higher: u128 = rng.random();
        let mut lower: u128 = rng.random();
        match b {
            x if x < 128 => {
                lower &= (1u128 << x) - 1;
                higher = 0;
            }
            x if (128..256).contains(&x) => higher &= (1u128 << (x - 128)) - 1,
            _ => {}
        };
        let mut limbs = [0u64; 4];
        limbs[0] = lower as u64;
        limbs[1] = (lower >> 64) as u64;
        limbs[2] = higher as u64;
        limbs[3] = (higher >> 64) as u64;
        U256::from_limbs(limbs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    #[test]
    fn next_respects_bit_width() {
        let g = UintGenerator::new(64, []);
        let mut rng = StdRng::seed_from_u64(1);
        for _ in 0..1000 {
            let v = g.next(&mut rng);
            assert!(v <= U256::from(u64::MAX), "{v} fits 64 bits");
        }
    }

    #[test]
    fn fixtures_are_sometimes_returned() {
        let f = U256::from(0x1234u64);
        let g = UintGenerator::new(64, [f]).with_weights(0, 100, 0);
        let mut rng = StdRng::seed_from_u64(2);
        for _ in 0..50 {
            assert_eq!(g.next(&mut rng), f);
        }
    }

    #[test]
    fn edges_are_within_3_of_extremes() {
        let g = UintGenerator::new(32, []).with_weights(100, 0, 0);
        let mut rng = StdRng::seed_from_u64(3);
        let max = g.type_max();
        for _ in 0..100 {
            let v = g.next(&mut rng);
            let near_zero = v <= U256::from(3u32);
            let near_max = v >= max - U256::from(3u32);
            assert!(
                near_zero || near_max,
                "edge candidate {v} not near 0 or {max}"
            );
        }
    }
}

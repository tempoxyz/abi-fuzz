//! Mixed-distribution `Int` generator: edges + fixtures + uniform-by-bit-width.
//!
//! Mirrors [`super::UintGenerator`] for signed types. Edge sampling covers four
//! quadrants — `±0`, near-`min`, near-`max` — to keep two's-complement boundary
//! behaviour easy to hit. Uniform sampling does **not** cover `intN::MIN`
//! exactly (it falls out of the abs encoding); the edge bias closes that gap.

use alloy_primitives::{I256, Sign, U256};
use rand::{Rng, RngCore};

use super::uint::{DEFAULT_EDGE_WEIGHT, DEFAULT_FIXTURES_WEIGHT, DEFAULT_RANDOM_WEIGHT};

/// Mixed-distribution signed integer generator.
#[derive(Debug, Clone)]
pub struct IntGenerator {
    bits: usize,
    fixtures: Vec<I256>,
    edge_weight: u32,
    fixtures_weight: u32,
    random_weight: u32,
}

impl IntGenerator {
    /// Construct a generator for `Int(bits)` with the given fixtures.
    pub fn new(bits: usize, fixtures: impl IntoIterator<Item = I256>) -> Self {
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

    /// Generate one value.
    pub fn next(&self, rng: &mut dyn RngCore) -> I256 {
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

    fn edge(&self, rng: &mut dyn RngCore) -> I256 {
        let offset = I256::from_raw(U256::from(rng.random_range(0..4u32)));
        let umax: U256 = (U256::from(1) << (self.bits - 1)) - U256::from(1);
        match rng.random_range(0..4u32) {
            0 => {
                I256::overflowing_from_sign_and_abs(Sign::Negative, umax + U256::from(1)).0 + offset
            }
            1 => -offset - I256::ONE,
            2 => offset,
            3 => I256::overflowing_from_sign_and_abs(Sign::Positive, umax).0 - offset,
            _ => unreachable!(),
        }
    }

    fn fixture_or_random(&self, rng: &mut dyn RngCore) -> I256 {
        if self.fixtures.is_empty() {
            return self.random(rng);
        }
        let idx = rng.random_range(0..self.fixtures.len());
        self.fixtures[idx]
    }

    fn random(&self, rng: &mut dyn RngCore) -> I256 {
        let b = rng.random_range(0..=self.bits);
        if b == 0 {
            return I256::ZERO;
        }
        let mut higher: u128 = rng.random();
        let mut lower: u128 = rng.random();
        match b - 1 {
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
        let sign = if rng.random::<bool>() {
            Sign::Positive
        } else {
            Sign::Negative
        };
        I256::overflowing_from_sign_and_abs(sign, U256::from_limbs(limbs)).0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    #[test]
    fn fixtures_are_sometimes_returned() {
        let f = I256::from_raw(U256::from(0xCAFEu64));
        let g = IntGenerator::new(64, [f]).with_weights(0, 100, 0);
        let mut rng = StdRng::seed_from_u64(1);
        for _ in 0..50 {
            assert_eq!(g.next(&mut rng), f);
        }
    }

    #[test]
    fn random_int_does_not_panic_on_full_width() {
        let g = IntGenerator::new(256, []).with_weights(0, 0, 100);
        let mut rng = StdRng::seed_from_u64(2);
        for _ in 0..256 {
            let _ = g.next(&mut rng);
        }
    }

    #[test]
    fn edge_int_visits_all_four_corners() {
        let g = IntGenerator::new(32, []).with_weights(100, 0, 0);
        let mut rng = StdRng::seed_from_u64(3);
        let umax: U256 = (U256::from(1) << 31) - U256::from(1);
        let positive_corner = I256::overflowing_from_sign_and_abs(Sign::Positive, umax).0;
        let negative_corner =
            I256::overflowing_from_sign_and_abs(Sign::Negative, umax + U256::from(1)).0;
        let (mut saw_zero, mut saw_neg, mut saw_pos) = (false, false, false);
        for _ in 0..400 {
            let v = g.next(&mut rng);
            if v.unsigned_abs() <= U256::from(3u32) {
                saw_zero = true;
            }
            if v <= negative_corner + I256::from_raw(U256::from(3u32)) {
                saw_neg = true;
            }
            if v >= positive_corner - I256::from_raw(U256::from(3u32)) {
                saw_pos = true;
            }
        }
        assert!(saw_zero, "should sometimes land near 0");
        assert!(saw_neg, "should sometimes land near intN::MIN");
        assert!(saw_pos, "should sometimes land near intN::MAX");
    }
}

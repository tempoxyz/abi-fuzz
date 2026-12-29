//! Mixed-distribution `Uint` generator: edges + fixtures + uniform-by-bit-width.
//!
//! Follows the foundry `UintStrategy` distribution at whatever width is requested:
//! * [`MixWeights::edge`] — values within `3` of `0` or the type max.
//! * [`MixWeights::fixtures`] — random pick among the caller fixtures that fit.
//! * [`MixWeights::random`] — [`sampler::sample_uint_log_uniform`]: a bit width
//!   `b ∈ [0, bits]` uniformly, then a uniform value below `2^b`.
//!
//! The generator owns the fixtures and weights; sampling takes the width and an
//! `&mut dyn RngCore`, leaving worker-local seeding to the caller.

use super::{MixSource, MixWeights, sampler};
use crate::width;
use alloy_primitives::U256;
use rand::{Rng, RngCore};

/// Mixed-distribution unsigned integer generator for every `uint` width.
#[derive(Debug, Clone)]
pub struct UintGenerator {
    /// Sorted by bit length, so the fixtures that fit a width form a prefix.
    fixtures: Vec<U256>,
    weights: MixWeights,
}

impl UintGenerator {
    /// Construct a generator from caller fixtures and source weights.
    ///
    /// # Panics
    ///
    /// If the weights sum to zero or overflow `u32`.
    pub fn new(fixtures: impl IntoIterator<Item = U256>, weights: MixWeights) -> Self {
        weights.assert_valid();
        let mut fixtures: Vec<_> = fixtures.into_iter().collect();
        fixtures.sort_unstable_by_key(|fixture| fixture.bit_len());
        Self { fixtures, weights }
    }

    /// Generate one `uint<bits>` value. Fixtures wider than `bits` are never
    /// returned; when none fit, a fixture draw falls back to a random value.
    pub fn next(&self, bits: usize, rng: &mut dyn RngCore) -> U256 {
        let fitting = &self.fixtures[..self
            .fixtures
            .partition_point(|fixture| fixture.bit_len() <= bits)];
        match self.weights.pick(rng) {
            MixSource::Edge => {
                let is_min = rng.random::<bool>();
                let offset = U256::from(rng.random_range(0..4u32));
                if is_min {
                    offset
                } else {
                    width::uint_max(bits).saturating_sub(offset)
                }
            }
            MixSource::Fixture if !fitting.is_empty() => {
                fitting[rng.random_range(0..fitting.len())]
            }
            MixSource::Fixture | MixSource::Random => sampler::sample_uint_log_uniform(bits, rng),
        }
    }
}

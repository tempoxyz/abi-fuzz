//! Mixed-distribution `Int` generator: edges + fixtures + uniform-by-bit-width.
//!
//! Mirrors [`super::UintGenerator`] for signed types. Edge sampling covers four
//! quadrants — near `min`, just below zero, just above zero, near `max` — to
//! keep two's-complement boundary behaviour easy to hit.

use super::{MixSource, MixWeights, sampler};
use crate::width;
use alloy_primitives::{I256, U256};
use rand::{Rng, RngCore};

/// Mixed-distribution signed integer generator for every `int` width.
#[derive(Debug, Clone)]
pub struct IntGenerator {
    /// Sorted by the smallest width that holds each fixture, so the fixtures
    /// that fit a width form a prefix.
    fixtures: Vec<I256>,
    weights: MixWeights,
}

impl IntGenerator {
    /// Construct a generator from caller fixtures and source weights.
    ///
    /// # Panics
    ///
    /// If the weights sum to zero or overflow `u32`.
    pub fn new(fixtures: impl IntoIterator<Item = I256>, weights: MixWeights) -> Self {
        weights.assert_valid();
        let mut fixtures: Vec<_> = fixtures.into_iter().collect();
        fixtures.sort_unstable_by_key(|&fixture| width::int_width(fixture));
        Self { fixtures, weights }
    }

    /// Generate one `int<bits>` value. Fixtures outside the `int<bits>` range
    /// are never returned; when none fit, a fixture draw falls back to a random
    /// value.
    pub fn next(&self, bits: usize, rng: &mut dyn RngCore) -> I256 {
        let fitting = &self.fixtures[..self
            .fixtures
            .partition_point(|&fixture| width::int_width(fixture) <= bits)];
        match self.weights.pick(rng) {
            MixSource::Edge => {
                let offset = I256::from_raw(U256::from(rng.random_range(0..4u32)));
                match rng.random_range(0..4u32) {
                    0 => width::int_min(bits) + offset,
                    1 => -offset - I256::ONE,
                    2 => offset,
                    _ => width::int_max(bits) - offset,
                }
            }
            MixSource::Fixture if !fitting.is_empty() => {
                fitting[rng.random_range(0..fitting.len())]
            }
            MixSource::Fixture | MixSource::Random => sampler::sample_int_log_uniform(bits, rng),
        }
    }
}

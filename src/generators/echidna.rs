//! [`EchidnaGenerator`] — weighted integer sampling inspired by Echidna's
//! [`getRandomUint` / `getRandomInt` sampling strategy][reference].
//!
//! Bucket selection weights match that reference, but the resulting distributions
//! differ. In particular, the power-of-two bounds differ, remainder-based sampling
//! is biased, and the signed near-zero bucket gives zero twice the probability of
//! each nonzero value. See the [distribution comparison] for details.
//!
//! [reference]: https://github.com/crytic/echidna/blob/0ea96cb9529096fdda00a0076cb4d402bde998b4/lib/Echidna/ABI.hs#L167-L198
//! [distribution comparison]: https://github.com/tempoxyz/abi-fuzz/blob/main/docs/ECHIDNA_SAMPLING.md
//!
//! Optional alternative to [`crate::generators::RandomGenerator`]'s default
//! uniform distribution. Same `Generator` trait — drop in wherever a generator
//! is expected.
//!
//! For `uintN`, four weighted buckets:
//! - 2/21 (~9.5%):  small uniform          `[0, min(1023, 2^n - 1)]`
//! - 16/21 (~76%):  remainder-based        `[0, 2^n - 5]`
//! - 2/21 (~9.5%):  near-max boundary       `[2^n - 5, 2^n - 1]`
//! - 1/21 (~4.8%):  power-of-two neighbour  `[2^floor(exp/2), 2^exp - 1]`,
//!   with `exp` uniform in `[min(20, n), n]` and remainder-based interval sampling.
//!
//! For `intN`, two buckets:
//! - 1/10 (10%):    magnitude uniform in `[0, 1023]`, then a random sign
//! - 9/10 (90%):    full range              `[-2^(n-1), 2^(n-1) - 1]`
//!
//! These ranges describe valid Solidity integer widths (`8, 16, ..., 256`).
//! The signed near-zero bucket is not clamped to the requested width and can
//! produce out-of-range values for `int8`.
//!
//! Non-int types delegate to a held [`RandomGenerator`] (note: composites like
//! `Array(Uint)` therefore use the fallback's distribution for nested ints, not
//! Echidna's).

use super::sampler;
use crate::{Generator, generators::RandomGenerator};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::{I256, U256};
use rand::{Rng, RngCore};

/// Weighted int/uint sampler inspired by Echidna's bucket strategy.
///
/// Bucket weights match the reference, but output distributions differ; see the
/// [comparison](https://github.com/tempoxyz/abi-fuzz/blob/main/docs/ECHIDNA_SAMPLING.md).
#[derive(Debug, Clone, Default)]
pub struct EchidnaGenerator {
    /// Fallback used for non-integer types (bool, address, bytes, …).
    pub fallback: RandomGenerator,
}

impl Generator for EchidnaGenerator {
    fn generate(&mut self, ty: &DynSolType, rng: &mut dyn RngCore) -> DynSolValue {
        match ty {
            DynSolType::Uint(b) => DynSolValue::Uint(echidna_uint(*b, rng), *b),
            DynSolType::Int(b) => DynSolValue::Int(echidna_int(*b, rng), *b),
            _ => self.fallback.generate(ty, rng),
        }
    }
}

/// Sample a `uintN` with Echidna-inspired bucket weights, not an identical distribution.
pub fn echidna_uint(bits: usize, rng: &mut dyn RngCore) -> U256 {
    let r = rng.random_range(0u8..21);
    let max = type_max_uint(bits);

    if r < 2 {
        // Bucket 1: small values [0, 1023]
        let cap = U256::from(1023u32).min(max);
        U256::from(rng.random_range(0u32..=cap.try_into().unwrap_or(u32::MAX)))
    } else if r < 18 {
        // Bucket 2: remainder-based sampling in [0, max-4] (modulo bias).
        let cap = max.saturating_sub(U256::from(4u32));
        sample_uint_uniform(rng) % (cap + U256::from(1u32))
    } else if r < 20 {
        // Bucket 3: near-max [max-4, max]
        let offset = U256::from(rng.random_range(0u8..=4));
        max.saturating_sub(offset)
    } else {
        // Bucket 4: power-of-two neighbourhood
        let lo = 20.min(bits);
        let exp = rng.random_range(lo..=bits);
        if exp == 0 {
            U256::ZERO
        } else {
            let high = if exp >= 256 {
                U256::MAX
            } else {
                (U256::from(1u32) << exp) - U256::from(1u32)
            };
            let low = U256::from(1u32) << (exp / 2);
            let span = high - low + U256::from(1u32);
            low + (sample_uint_uniform(rng) % span)
        }
    }
}

/// Sample an `intN` with Echidna-inspired bucket weights, not an identical distribution.
///
/// The near-zero bucket gives zero extra probability and may exceed `int8` bounds.
pub fn echidna_int(bits: usize, rng: &mut dyn RngCore) -> I256 {
    if rng.random_range(0u8..10) == 0 {
        let v = rng.random_range(0u32..=1023);
        if rng.random() {
            I256::from_raw(U256::from(v))
        } else {
            -I256::from_raw(U256::from(v))
        }
    } else {
        let raw = sample_uint_uniform(rng);
        if bits == 256 {
            I256::from_raw(raw)
        } else {
            let m = U256::from(1u32) << bits;
            let v = raw % m;
            let sign_bit = U256::from(1u32) << (bits - 1);
            if v >= sign_bit {
                I256::from_raw(v.wrapping_sub(m))
            } else {
                I256::from_raw(v)
            }
        }
    }
}

fn type_max_uint(bits: usize) -> U256 {
    if bits >= 256 {
        U256::MAX
    } else {
        (U256::from(1u32) << bits) - U256::from(1u32)
    }
}

fn sample_uint_uniform(rng: &mut dyn RngCore) -> U256 {
    U256::from_be_bytes(<[u8; 32]>::from(sampler::sample_word(rng)))
}

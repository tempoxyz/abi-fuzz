//! [`EchidnaGenerator`] — weighted integer sampling inspired by Echidna's
//! [`getRandomUint` / `getRandomInt` sampling strategy][reference].
//!
//! Bucket weights and uniform interval sampling follow that reference. Small-value
//! buckets are clamped to the type's range, and small widths use an ordered power
//! exponent interval. See the [distribution comparison] for details.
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
//! - 16/21 (~76%):  broad uniform          `[0, 2^n - 5]`
//! - 2/21 (~9.5%):  near-max boundary       `[2^n - 5, 2^n - 1]`
//! - 1/21 (~4.8%):  power-of-two neighbour  `[2^floor(exp/2), 2^exp]`,
//!   with `exp` uniform in `[min(20, n - 5), n - 5]` and uniform interval sampling.
//!
//! For `intN`, two buckets:
//! - 1/10 (10%):    near-zero uniform       `[max(-1023, -2^(n-1)), min(1023, 2^(n-1) - 1)]`
//! - 9/10 (90%):    full range              `[-2^(n-1), 2^(n-1) - 1]`
//!
//! These ranges describe valid Solidity integer widths (`8, 16, ..., 256`).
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
    assert!(
        (8..=256).contains(&bits),
        "integer width must be in 8..=256"
    );
    let r = rng.random_range(0u8..21);
    let max = type_max_uint(bits);

    if r < 2 {
        // Bucket 1: small values [0, 1023]
        let cap = U256::from(1023u32).min(max);
        U256::from(rng.random_range(0u32..=cap.try_into().unwrap_or(u32::MAX)))
    } else if r < 18 {
        // Bucket 2: uniform on [0, max-4], using rejection to avoid modulo bias.
        sample_uint_range(U256::ZERO, max - U256::from(4u32), rng)
    } else if r < 20 {
        // Bucket 3: near-max [max-4, max]
        let offset = U256::from(rng.random_range(0u8..=4));
        max.saturating_sub(offset)
    } else {
        // Bucket 4: power-of-two neighbourhood
        let max_exp = bits - 5;
        let exp = rng.random_range(20.min(max_exp)..=max_exp);
        let low = U256::from(1u32) << (exp / 2);
        let high = U256::from(1u32) << exp;
        sample_uint_range(low, high, rng)
    }
}

/// Sample an `intN` with Echidna-inspired bucket weights, not an identical distribution.
///
/// The near-zero bucket is uniform on `[-1023, 1023]` intersected with the type's
/// range. Zero has the same conditional probability as every other value.
pub fn echidna_int(bits: usize, rng: &mut dyn RngCore) -> I256 {
    assert!(
        (8..=256).contains(&bits),
        "integer width must be in 8..=256"
    );
    if rng.random_range(0u8..10) == 0 {
        // Eleven bits already contain the entire near-zero interval.
        let limit = 1i32 << (bits.min(11) - 1);
        I256::try_from(rng.random_range((-limit).max(-1023)..=(limit - 1).min(1023)))
            .expect("near-zero sample fits I256")
    } else {
        sampler::sample_int(bits, rng)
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

/// Uniform inclusive interval, including intervals ending at U256::MAX.
fn sample_uint_range(low: U256, high: U256, rng: &mut dyn RngCore) -> U256 {
    let max_offset = high - low;
    if max_offset == U256::ZERO {
        return low;
    }
    // Mask to the smallest covering power-of-two domain, then reject its tail.
    // Each accepted offset has equally many preimages; acceptance exceeds 1/2.
    let mask = U256::MAX >> (256 - max_offset.bit_len());
    loop {
        let offset = sample_uint_uniform(rng) & mask;
        if offset <= max_offset {
            return low + offset;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};
    use std::collections::VecDeque;

    struct TestRng {
        choices: VecDeque<u64>,
        words: VecDeque<U256>,
        fallback: StdRng,
    }

    impl TestRng {
        fn new(choices: &[u64], words: &[U256]) -> Self {
            Self {
                choices: choices.iter().copied().collect(),
                words: words.iter().copied().collect(),
                fallback: StdRng::seed_from_u64(42),
            }
        }
    }

    impl RngCore for TestRng {
        fn next_u32(&mut self) -> u32 {
            self.choices
                .pop_front()
                .map_or_else(|| self.fallback.next_u32(), |v| v as u32)
        }

        fn next_u64(&mut self) -> u64 {
            self.choices
                .pop_front()
                .unwrap_or_else(|| self.fallback.next_u64())
        }

        fn fill_bytes(&mut self, dest: &mut [u8]) {
            if let Some(word) = self.words.pop_front() {
                dest.copy_from_slice(&word.to_be_bytes::<32>());
            } else {
                self.fallback.fill_bytes(dest);
            }
        }
    }

    #[test]
    fn near_zero_includes_both_clamped_endpoints() {
        for (bits, low, high) in [(8, -128, 127), (16, -1023, 1023), (256, -1023, 1023)] {
            for (choice, expected) in [(0, low), (u32::MAX as u64, high)] {
                let mut rng = TestRng::new(&[0, choice], &[]);
                assert_eq!(
                    echidna_int(bits, &mut rng),
                    I256::try_from(expected).unwrap()
                );
            }
        }
    }

    #[test]
    fn near_zero_does_not_double_zero_probability() {
        let mut rng = TestRng::new(&[], &[]);
        let mut counts = [0usize; 2047];
        for _ in 0..204_700 {
            rng.choices.push_back(0); // Force the 10% near-zero bucket.
            let value = i32::try_from(echidna_int(16, &mut rng)).unwrap();
            counts[(value + 1023) as usize] += 1;
        }
        // Expected count is 100 per value; the old sign/magnitude sampler
        // assigned approximately 200 to zero. Fixed seed keeps this repeatable.
        assert!(
            (60..=140).contains(&counts[1023]),
            "zero count: {}",
            counts[1023]
        );
        assert!(counts.iter().all(|&count| count > 0));
    }

    #[test]
    fn broad_bucket_rejects_tail_instead_of_reducing_modulo() {
        let words = [252u32, 253, 254, 255, 251].map(U256::from);
        // A half-scale selector picks the broad bucket (10 of 21).
        let mut rng = TestRng::new(&[1 << 31], &words);
        assert_eq!(echidna_uint(8, &mut rng), U256::from(251));
        assert!(
            rng.words.is_empty(),
            "all four out-of-range words must be rejected"
        );
    }

    #[test]
    fn uniform_interval_handles_full_width_and_singletons() {
        let mut rng = TestRng::new(&[], &[U256::MAX, U256::ZERO]);
        assert_eq!(sample_uint_range(U256::MAX, U256::MAX, &mut rng), U256::MAX);
        assert_eq!(
            sample_uint_range(U256::ZERO, U256::MAX, &mut rng),
            U256::MAX
        );
        assert_eq!(
            sample_uint_range(U256::ZERO, U256::MAX, &mut rng),
            U256::ZERO
        );
        assert!(rng.words.is_empty());
    }

    #[test]
    fn power_bucket_uses_reference_exponents_and_inclusive_endpoints() {
        for bits in [8, 16, 24, 32, 256] {
            for (choice, exp) in [(0, 20.min(bits - 5)), (u64::MAX, bits - 5)] {
                let low = U256::ONE << (exp / 2);
                let high = U256::ONE << exp;
                for (word, expected) in [(U256::ZERO, low), (high - low, high)] {
                    let mut rng = TestRng::new(&[u32::MAX as u64, choice], &[word]);
                    assert_eq!(
                        echidna_uint(bits, &mut rng),
                        expected,
                        "uint{bits}, e={exp}"
                    );
                    assert!(rng.words.is_empty());
                }
            }
        }
    }

    #[test]
    fn generated_integers_stay_in_bounds_for_every_solidity_width() {
        let mut rng = StdRng::seed_from_u64(7);
        let mut generator = EchidnaGenerator::default();
        for bits in (8..=256).step_by(8) {
            let signed_max = I256::from_raw(U256::MAX >> (257 - bits));
            let signed_min = -signed_max - I256::ONE;
            for _ in 0..1024 {
                let DynSolValue::Int(value, width) =
                    generator.generate(&DynSolType::Int(bits), &mut rng)
                else {
                    panic!("expected signed value");
                };
                assert_eq!(width, bits);
                assert!(
                    (signed_min..=signed_max).contains(&value),
                    "int{bits}: {value}"
                );
                let DynSolValue::Uint(value, width) =
                    generator.generate(&DynSolType::Uint(bits), &mut rng)
                else {
                    panic!("expected unsigned value");
                };
                assert_eq!(width, bits);
                assert!(value <= U256::MAX >> (256 - bits), "uint{bits}: {value}");
            }
        }
    }
}

//! Built-in [`Generator`] implementations.
//!
//! - [`RandomGenerator`] — type-driven uniform / log-uniform / mixed sampler
//!   with optional dictionary biasing.
//! - [`EchidnaGenerator`] — Echidna-style weighted-bucket int/uint sampler.
//! - [`IntGenerator`] / [`UintGenerator`] — leaf samplers used by
//!   [`IntDistribution::Mixed`] / [`UintDistribution::Mixed`]; reusable when
//!   building your own [`Generator`].
//!
//! All implementations are optional — bring your own by `impl Generator for
//! YourThing`. The leaf samplers in [`sampler`] are the reusable building
//! blocks for the per-type uniform / log-uniform draws.

use crate::{Constraints, Dictionary, Generator, NoDict, Weighted};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::{Address, I256, U256};
use rand::{Rng, RngCore};

mod echidna;
mod int;
pub mod sampler;
mod uint;

pub use echidna::{EchidnaGenerator, echidna_int, echidna_uint};
pub use int::IntGenerator;
pub use uint::UintGenerator;

const REPEAT_ARRAY_VALUE_CHANCE_NUMERATOR: u32 = 5;
const REPEAT_ARRAY_VALUE_CHANCE_DENOMINATOR: u32 = 100;

/// Default random generator.
///
/// Composites (tuple/array/struct) recurse through `self.generate`, so swapping
/// in a different `IntDistribution` / `UintDistribution` propagates to every
/// nested integer leaf. By default samples every primitive uniformly at random
/// over its full type domain.
///
/// The dictionary is owned per-instance (`D: Dictionary`) — no `Arc`, no
/// `dyn` dispatch. Per-worker fuzzers can construct their own
/// `RandomGenerator<MyDict>` and any underlying shared state lives inside
/// `MyDict` (e.g. a `Clone`-able handle to a shared dictionary). Use
/// [`NoDict`] (the default) to disable dictionary biasing entirely.
///
/// When `dict_bias > 0`, every `generate` call rolls a `dict_bias`-out-of-100
/// die and consults `dict` first; on `None` the call falls through to
/// type-driven random sampling. See [`crate::dict`] for the rationale.
#[derive(Debug, Clone)]
pub struct RandomGenerator<D: Dictionary = NoDict> {
    /// Maximum length for dynamic arrays.
    pub max_array_len: usize,
    /// Maximum length for `bytes` and `string`.
    pub max_bytes_len: usize,
    /// Distribution to use for `int<bits>` values.
    pub int: IntDistribution,
    /// Distribution to use for `uint<bits>` values.
    pub uint: UintDistribution,
    /// Per-instance dictionary consulted before random sampling.
    pub dict: D,
    /// Probability (out of 100) of consulting `dict` before random sampling.
    /// `0` = never (effectively pure-random regardless of `D`); `100` =
    /// always.
    pub dict_bias: u8,
}

impl Default for RandomGenerator<NoDict> {
    fn default() -> Self {
        Self {
            max_array_len: 32,
            max_bytes_len: 32,
            int: IntDistribution::Uniform,
            uint: UintDistribution::Uniform,
            dict: NoDict,
            dict_bias: 0,
        }
    }
}

impl<D: Dictionary> Generator for RandomGenerator<D> {
    fn generate(&mut self, ty: &DynSolType, rng: &mut dyn RngCore) -> DynSolValue {
        if self.dict_bias > 0
            && rng.random_ratio(self.dict_bias.min(100) as u32, 100)
            && let Some(value) = self.dict.sample(ty, rng)
        {
            return value;
        }
        match ty {
            DynSolType::Bool => DynSolValue::Bool(sampler::sample_bool(rng)),
            DynSolType::Address => DynSolValue::Address(sampler::sample_address(rng)),
            DynSolType::Function => DynSolValue::Function(sampler::sample_function(rng)),
            DynSolType::Bytes => {
                DynSolValue::Bytes(sampler::sample_bytes(self.max_bytes_len, rng).to_vec())
            }
            DynSolType::String => {
                DynSolValue::String(sampler::sample_string(self.max_bytes_len, rng))
            }
            DynSolType::FixedBytes(n) => {
                DynSolValue::FixedBytes(sampler::sample_fixed_bytes(*n, rng), *n)
            }
            DynSolType::Uint(n) => DynSolValue::Uint(self.uint.sample(*n, rng), *n),
            DynSolType::Int(n) => DynSolValue::Int(self.int.sample(*n, rng), *n),
            DynSolType::Tuple(types) => {
                DynSolValue::Tuple(types.iter().map(|t| self.generate(t, rng)).collect())
            }
            DynSolType::FixedArray(elem, n) => {
                DynSolValue::FixedArray(self.generate_array_values(elem, *n, rng))
            }
            DynSolType::Array(elem) => {
                let len = rng.random_range(0..=self.max_array_len);
                DynSolValue::Array(self.generate_array_values(elem, len, rng))
            }
            DynSolType::CustomStruct {
                name,
                prop_names,
                tuple,
            } => DynSolValue::CustomStruct {
                name: name.clone(),
                prop_names: prop_names.clone(),
                tuple: tuple.iter().map(|t| self.generate(t, rng)).collect(),
            },
        }
    }

    fn generate_constrained(
        &mut self,
        ty: &DynSolType,
        constraints: Option<&Constraints>,
        rng: &mut dyn RngCore,
    ) -> DynSolValue {
        let Some(constraints) = constraints else {
            return self.generate(ty, rng);
        };

        if self.dict_bias > 0
            && rng.random_ratio(self.dict_bias.min(100) as u32, 100)
            && let Some(value) = self.dict.sample(ty, rng)
            && constraints.satisfied_by(&value)
        {
            return value;
        }

        match ty {
            DynSolType::Address => DynSolValue::Address(constrained_address(
                sampler::sample_address(rng),
                constraints,
                rng,
            )),
            DynSolType::Uint(n) => DynSolValue::Uint(
                constrained_uint(self.uint.sample(*n, rng), *n, constraints, rng),
                *n,
            ),
            DynSolType::Int(n) => DynSolValue::Int(
                constrained_int(self.int.sample(*n, rng), *n, constraints, rng),
                *n,
            ),
            DynSolType::Bytes => DynSolValue::Bytes(
                sampler::sample_bytes(constraints.max_len.unwrap_or(self.max_bytes_len), rng)
                    .to_vec(),
            ),
            DynSolType::String => DynSolValue::String(sampler::sample_string(
                constraints.max_len.unwrap_or(self.max_bytes_len),
                rng,
            )),
            DynSolType::Array(elem) => {
                let len = rng.random_range(0..=constraints.max_len.unwrap_or(self.max_array_len));
                DynSolValue::Array(self.generate_array_values(elem, len, rng))
            }
            _ => self.generate(ty, rng),
        }
    }
}

impl<D: Dictionary> RandomGenerator<D> {
    fn generate_array_values(
        &mut self,
        elem: &DynSolType,
        len: usize,
        rng: &mut dyn RngCore,
    ) -> Vec<DynSolValue> {
        if len > 0
            && rng.random_ratio(
                REPEAT_ARRAY_VALUE_CHANCE_NUMERATOR,
                REPEAT_ARRAY_VALUE_CHANCE_DENOMINATOR,
            )
        {
            vec![self.generate(elem, rng); len]
        } else {
            (0..len).map(|_| self.generate(elem, rng)).collect()
        }
    }
}

fn constrained_address(
    sampled: Address,
    constraints: &Constraints,
    rng: &mut dyn RngCore,
) -> Address {
    if constraints.satisfied_by(&DynSolValue::Address(sampled)) {
        return sampled;
    }

    loop {
        let candidate = sampler::sample_address(rng);
        if constraints.satisfied_by(&DynSolValue::Address(candidate)) {
            return candidate;
        }
    }
}

fn constrained_uint(
    sampled: U256,
    bits: usize,
    constraints: &Constraints,
    rng: &mut dyn RngCore,
) -> U256 {
    let type_max = uint_max(bits);
    let min = constraints
        .min
        .as_ref()
        .and_then(DynSolValue::as_uint)
        .map(|(value, _)| value.min(type_max))
        .unwrap_or(U256::ZERO);
    let max = constraints
        .max
        .as_ref()
        .and_then(DynSolValue::as_uint)
        .map(|(value, _)| value.min(type_max))
        .unwrap_or(type_max);
    let (mut min, mut max) = if min <= max { (min, max) } else { (max, min) };
    (min, max) = weighted_uint_bounds(min, max, constraints.weighted, rng);
    constrain_uint_to_range(sampled, min, max)
}

fn constrained_int(
    sampled: I256,
    bits: usize,
    constraints: &Constraints,
    rng: &mut dyn RngCore,
) -> I256 {
    let type_min = int_min(bits);
    let type_max = int_max(bits);
    let min = constraints
        .min
        .as_ref()
        .and_then(DynSolValue::as_int)
        .map(|(value, _)| value.clamp(type_min, type_max))
        .unwrap_or(type_min);
    let max = constraints
        .max
        .as_ref()
        .and_then(DynSolValue::as_int)
        .map(|(value, _)| value.clamp(type_min, type_max))
        .unwrap_or(type_max);
    let (mut min, mut max) = if min <= max { (min, max) } else { (max, min) };
    (min, max) = weighted_int_bounds(min, max, constraints.weighted, rng);
    constrain_int_to_range(sampled, min, max)
}

fn constrain_uint_to_range(value: U256, min: U256, max: U256) -> U256 {
    if min == U256::ZERO && max == U256::MAX {
        return value;
    }
    if min == max {
        return min;
    }
    min + (value % ((max - min) + U256::ONE))
}

fn constrain_int_to_range(value: I256, min: I256, max: I256) -> I256 {
    if min == I256::MIN && max == I256::MAX {
        return value;
    }
    if min == max {
        return min;
    }
    let range = max
        .saturating_sub(min)
        .saturating_add(I256::ONE)
        .unsigned_abs();
    let offset = U256::from(value.unsigned_abs()) % range;
    if value.is_negative() {
        max - I256::from_raw(offset)
    } else {
        min + I256::from_raw(offset)
    }
}

fn weighted_uint_bounds(
    min: U256,
    max: U256,
    weighted: Weighted,
    rng: &mut dyn RngCore,
) -> (U256, U256) {
    if weighted == Weighted::None || min >= max || !rng.random_ratio(2, 3) {
        return (min, max);
    }
    let third = (max - min) / U256::from(3);
    if third.is_zero() {
        return (min, max);
    }
    match weighted {
        Weighted::None => (min, max),
        Weighted::Min => (min, min + third),
        Weighted::Max => (max - third, max),
    }
}

fn weighted_int_bounds(
    min: I256,
    max: I256,
    weighted: Weighted,
    rng: &mut dyn RngCore,
) -> (I256, I256) {
    if weighted == Weighted::None || min >= max || !rng.random_ratio(2, 3) {
        return (min, max);
    }
    let third = I256::from_raw(max.saturating_sub(min).unsigned_abs() / U256::from(3));
    if third.is_zero() {
        return (min, max);
    }
    match weighted {
        Weighted::None => (min, max),
        Weighted::Min => (min, min + third),
        Weighted::Max => (max - third, max),
    }
}

fn uint_max(bits: usize) -> U256 {
    if bits == 256 {
        U256::MAX
    } else {
        (U256::ONE << bits) - U256::ONE
    }
}

fn int_min(bits: usize) -> I256 {
    if bits == 256 {
        I256::MIN
    } else {
        -I256::from_raw(U256::ONE << (bits - 1))
    }
}

fn int_max(bits: usize) -> I256 {
    if bits == 256 {
        I256::MAX
    } else {
        I256::from_raw((U256::ONE << (bits - 1)) - U256::ONE)
    }
}

/// Distribution used by [`RandomGenerator`] for signed integers.
#[derive(Debug, Clone, Default)]
pub enum IntDistribution {
    /// Uniform over the full type range. See [`sampler::sample_int`].
    #[default]
    Uniform,
    /// Log-uniform: pick a bit-width uniformly in `0..=bits`, then a uniform
    /// value of exactly that width. Each magnitude bucket gets similar mass.
    LogUniform,
    /// Edge cases + caller fixtures + a uniform-by-bit-width random.
    /// Mirrors the legacy foundry `IntStrategy`.
    Mixed(IntGenerator),
}

impl IntDistribution {
    /// Generate a value of the given bit-width using this distribution.
    pub fn sample(&self, bits: usize, rng: &mut dyn RngCore) -> I256 {
        match self {
            Self::Uniform => sampler::sample_int(bits, rng),
            Self::LogUniform => sampler::sample_int_log_uniform(bits, rng),
            Self::Mixed(g) => g.next(rng),
        }
    }
}

/// Distribution used by [`RandomGenerator`] for unsigned integers.
#[derive(Debug, Clone, Default)]
pub enum UintDistribution {
    /// Uniform over the full type range. See [`sampler::sample_uint`].
    #[default]
    Uniform,
    /// Log-uniform: pick a bit-width uniformly in `0..=bits`, then a uniform
    /// value of exactly that width. Each magnitude bucket gets similar mass.
    LogUniform,
    /// Edge cases + caller fixtures + a uniform-by-bit-width random.
    /// Mirrors the legacy foundry `UintStrategy`.
    Mixed(UintGenerator),
}

impl UintDistribution {
    /// Generate a value of the given bit-width using this distribution.
    pub fn sample(&self, bits: usize, rng: &mut dyn RngCore) -> U256 {
        match self {
            Self::Uniform => sampler::sample_uint(bits, rng),
            Self::LogUniform => sampler::sample_uint_log_uniform(bits, rng),
            Self::Mixed(g) => g.next(rng),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand_chacha::ChaCha12Rng;

    #[test]
    fn constrained_uint_generation_respects_bounds() {
        let mut generator = RandomGenerator::default();
        let mut rng = ChaCha12Rng::seed_from_u64(1);
        let constraints = Constraints::uint(Some(U256::from(10)), Some(U256::from(20)));

        for _ in 0..64 {
            let value = generator
                .generate_constrained(&DynSolType::Uint(256), Some(&constraints), &mut rng)
                .as_uint()
                .unwrap()
                .0;
            assert!((U256::from(10)..=U256::from(20)).contains(&value));
        }
    }

    #[test]
    fn constrained_generation_respects_max_len() {
        let mut generator = RandomGenerator::default();
        let mut rng = ChaCha12Rng::seed_from_u64(2);
        let constraints = Constraints::max_len(3);

        for ty in [
            DynSolType::Bytes,
            DynSolType::String,
            DynSolType::Array(Box::new(DynSolType::Uint(256))),
        ] {
            for _ in 0..32 {
                let value = generator.generate_constrained(&ty, Some(&constraints), &mut rng);
                match value {
                    DynSolValue::Bytes(bytes) => assert!(bytes.len() <= 3),
                    DynSolValue::String(string) => assert!(string.chars().count() <= 3),
                    DynSolValue::Array(values) => assert!(values.len() <= 3),
                    _ => unreachable!("tested only variable-sized types"),
                }
            }
        }
    }

    #[test]
    fn constrained_address_generation_excludes_addresses() {
        let excluded = sampler::sample_address(&mut ChaCha12Rng::seed_from_u64(3));
        let mut generator = RandomGenerator::default();
        let mut rng = ChaCha12Rng::seed_from_u64(3);
        let constraints = Constraints::address_excluding([excluded]);

        for _ in 0..64 {
            let value = generator
                .generate_constrained(&DynSolType::Address, Some(&constraints), &mut rng)
                .as_address()
                .unwrap();
            assert_ne!(value, excluded);
        }
    }
}

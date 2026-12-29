//! Bit-width arithmetic for `uint<bits>` and `int<bits>` values held in 256-bit words.
//!
//! Every `bits` argument must be in `1..=256`.

use alloy_primitives::{I256, U256};

/// Largest `uint<bits>`.
pub(crate) fn uint_max(bits: usize) -> U256 {
    U256::MAX >> (256 - bits)
}

/// Largest `int<bits>`.
pub(crate) fn int_max(bits: usize) -> I256 {
    I256::from_raw(uint_max(bits) >> 1)
}

/// Smallest `int<bits>`.
pub(crate) fn int_min(bits: usize) -> I256 {
    !int_max(bits)
}

/// The low `bits` bits of `raw`.
pub(crate) fn truncate(raw: U256, bits: usize) -> U256 {
    raw & uint_max(bits)
}

/// The low `bits` bits of `raw` as a two's-complement `int<bits>`.
pub(crate) fn sign_extend(raw: U256, bits: usize) -> I256 {
    let shift = 256 - bits;
    I256::from_raw(raw << shift).asr(shift)
}

/// Smallest `bits` such that `int<bits>` holds `value`.
pub(crate) fn int_width(value: I256) -> usize {
    let magnitude = if value.is_negative() { !value } else { value };
    magnitude.into_raw().bit_len() + 1
}

#[cfg(test)]
mod tests {
    use super::{int_max, int_min, uint_max};
    use crate::{
        Generator, TokenSet, conforms,
        generators::{
            IntDistribution, IntGenerator, MixWeights, RandomGenerator, UintDistribution,
            UintGenerator, echidna_int, echidna_uint, sampler,
        },
    };
    use alloy_dyn_abi::{DynSolType, DynSolValue};
    use alloy_primitives::{Address, B256, I256, U256};
    use rand::{SeedableRng, rngs::StdRng};
    use test_case::test_case;

    const DRAWS: usize = 20_000;

    fn int(value: i64) -> I256 {
        I256::try_from(value).unwrap()
    }

    fn draws<T>(rng: &mut StdRng, mut draw: impl FnMut(&mut StdRng) -> Option<T>) -> Vec<T> {
        (0..DRAWS).filter_map(|_| draw(rng)).collect()
    }

    fn uint8(value: u64) -> DynSolValue {
        DynSolValue::Uint(U256::from(value), 8)
    }

    fn int8(value: i64) -> DynSolValue {
        DynSolValue::Int(int(value), 8)
    }

    fn bytes2(bytes: &[u8]) -> DynSolValue {
        DynSolValue::FixedBytes(B256::right_padding_from(bytes), 2)
    }

    fn pair() -> Vec<DynSolValue> {
        vec![uint8(1), Address::ZERO.into()]
    }

    #[test]
    fn mixed_samples_fit_the_requested_width() {
        let mut rng = StdRng::seed_from_u64(3);
        let wide = U256::ONE << 200;
        // No fixture fits 8 bits in the second row, so its fixture draws fall back to random values.
        for (uints, ints, mix, widths) in [
            (
                vec![wide, U256::from(7)],
                vec![I256::MIN, int(-3)],
                MixWeights::default(),
                vec![8, 256],
            ),
            (
                vec![U256::MAX],
                vec![I256::MAX],
                MixWeights {
                    edge: 0,
                    fixtures: 1,
                    random: 0,
                },
                vec![8],
            ),
        ] {
            let mut generator = RandomGenerator {
                uint: UintDistribution::Mixed(UintGenerator::new(uints.iter().copied(), mix)),
                int: IntDistribution::Mixed(IntGenerator::new(ints.iter().copied(), mix)),
                ..RandomGenerator::default()
            };
            for bits in widths {
                let uint = [U256::ZERO, uint_max(bits)]
                    .into_iter()
                    .chain(uints.clone());
                let sint = [int_min(bits), int_max(bits)]
                    .into_iter()
                    .chain(ints.clone());
                let expected: Vec<_> = uint
                    .map(|value| DynSolValue::Uint(value, bits))
                    .chain(sint.map(|value| DynSolValue::Int(value, bits)))
                    .collect();
                for ty in [DynSolType::Uint(bits), DynSolType::Int(bits)] {
                    let samples = draws(&mut rng, |rng| Some(generator.generate(&ty, rng)));
                    assert!(samples.iter().all(|value| conforms(&ty, value)), "{ty}");
                    for value in expected.iter().filter(|value| conforms(&ty, value)) {
                        assert!(samples.contains(value), "{ty} never produced {value:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn samplers_conform_and_int_log_uniform_reaches_both_bounds() {
        let mut rng = StdRng::seed_from_u64(7);
        let uints = [
            sampler::sample_uint,
            sampler::sample_uint_log_uniform,
            echidna_uint,
        ];
        let ints = [
            sampler::sample_int,
            sampler::sample_int_log_uniform,
            echidna_int,
        ];
        for bits in (8..=256).step_by(8) {
            for _ in 0..200 {
                for sample in uints {
                    let value = DynSolValue::Uint(sample(bits, &mut rng), bits);
                    assert!(conforms(&DynSolType::Uint(bits), &value), "{value:?}");
                }
                for sample in ints {
                    let value = DynSolValue::Int(sample(bits, &mut rng), bits);
                    assert!(conforms(&DynSolType::Int(bits), &value), "{value:?}");
                }
            }
        }

        let values = draws(&mut rng, |rng| {
            Some(sampler::sample_int_log_uniform(8, rng))
        });
        assert!(values.contains(&int(-128)));
        assert!(values.contains(&int(127)));
        let zeros = values.iter().filter(|value| value.is_zero()).count();
        let minus_ones = values
            .iter()
            .filter(|&&value| value == I256::MINUS_ONE)
            .count();
        assert!(
            zeros.abs_diff(minus_ones) < DRAWS / 50,
            "0: {zeros}, -1: {minus_ones}"
        );
    }

    #[test_case("uint8", uint8(255) => true)]
    #[test_case("uint8", uint8(256) => false)]
    #[test_case("uint8", DynSolValue::Uint(U256::ONE, 16) => false)]
    #[test_case("uint8", DynSolValue::Bool(true) => false)]
    #[test_case("int8", int8(-128) => true)]
    #[test_case("int8", int8(127) => true)]
    #[test_case("int8", int8(128) => false)]
    #[test_case("int8", int8(-129) => false)]
    #[test_case("bytes2", bytes2(&[1]) => true)]
    #[test_case("bytes2", bytes2(&[1, 0, 1]) => false)]
    #[test_case("uint8[]", DynSolValue::Array(vec![uint8(1), uint8(256)]) => false)]
    #[test_case("bool[2]", DynSolValue::FixedArray(vec![DynSolValue::Bool(true)]) => false)]
    #[test_case("(uint8,address)", DynSolValue::Tuple(pair()) => true)]
    #[test_case("(uint8,address)", DynSolValue::Tuple(pair()[..1].to_vec()) => false)]
    #[test_case("(uint8,address)", DynSolValue::CustomStruct { name: "Pair".into(), prop_names: vec!["amount".into(), "owner".into()], tuple: pair() } => true)]
    fn conforms_and_token_sets_reject_values_outside_their_type(
        ty: &str,
        value: DynSolValue,
    ) -> bool {
        let ty: DynSolType = ty.parse().unwrap();
        let conforming = conforms(&ty, &value);
        let mut tokens = TokenSet::default();
        assert_eq!(tokens.insert(ty.clone(), value.clone()), conforming);
        assert_eq!(tokens.len(), usize::from(conforming));
        assert_eq!(
            TokenSet::from_pairs([(ty, value)]).len(),
            usize::from(conforming)
        );
        conforming
    }

    #[test]
    fn bounds_match_solidity_limits() {
        assert_eq!(
            (uint_max(8), int_min(8), int_max(8)),
            (U256::from(255), int(-128), int(127))
        );
        assert_eq!(
            (uint_max(256), int_min(256), int_max(256)),
            (U256::MAX, I256::MIN, I256::MAX)
        );
    }
}

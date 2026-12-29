//! Bit-width arithmetic for `uint<bits>` and `int<bits>` values held in 256-bit words.
//!
//! Every `bits` argument must be in `1..=256`.

use alloy_primitives::{I256, U256};

/// Largest `uint<bits>`.
pub(crate) fn uint_max(bits: usize) -> U256 {
    debug_assert!((1..=256).contains(&bits), "bit width {bits} out of range");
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
    debug_assert!((1..=256).contains(&bits), "bit width {bits} out of range");
    let shift = 256 - bits;
    I256::from_raw(raw << shift).asr(shift)
}

/// Smallest `bits` such that `int<bits>` holds `value`.
pub(crate) fn int_width(value: I256) -> usize {
    let magnitude = if value.is_negative() { !value } else { value };
    magnitude.into_raw().bit_len() + 1
}

/// Integer values stay inside their ABI width, and the boundaries of that width
/// stay reachable.
#[cfg(test)]
mod tests {
    use super::{int_max, int_min, uint_max};
    use crate::{
        Generator, TokenSet, conforms,
        generators::{
            IntDistribution, IntGenerator, MixWeights, RandomGenerator, UintDistribution,
            UintGenerator, echidna_int, echidna_uint, sampler,
        },
        mutators::{mutate_int, mutate_uint},
    };
    use alloy_dyn_abi::{DynSolType, DynSolValue};
    use alloy_primitives::{Address, B256, I256, U256};
    use rand::{SeedableRng, rngs::StdRng};

    const DRAWS: usize = 20_000;
    const WIDTHS: [usize; 5] = [8, 16, 64, 128, 256];

    fn int(value: i64) -> I256 {
        I256::try_from(value).unwrap()
    }

    /// The `Some` results of `DRAWS` calls to `draw`.
    fn draws<T>(rng: &mut StdRng, mut draw: impl FnMut(&mut StdRng) -> Option<T>) -> Vec<T> {
        (0..DRAWS).filter_map(|_| draw(rng)).collect()
    }

    fn weights(edge: u32, fixtures: u32, random: u32) -> MixWeights {
        MixWeights {
            edge,
            fixtures,
            random,
        }
    }

    #[test]
    fn integer_mutations_reach_every_boundary() {
        let mut rng = StdRng::seed_from_u64(1);
        for bits in WIDTHS {
            let uint = |value| DynSolValue::Uint(value, bits);
            let sint = |value| DynSolValue::Int(value, bits);
            // Reaching the max from -1 crosses zero.
            for (start, target) in [
                (uint(uint_max(bits) - U256::ONE), uint(uint_max(bits))),
                (sint(I256::MINUS_ONE), sint(int_max(bits))),
                (sint(int_min(bits) + I256::ONE), sint(int_min(bits))),
            ] {
                let ty = start.as_type().unwrap();
                let mutated = draws(&mut rng, |rng| match start {
                    DynSolValue::Uint(value, _) => mutate_uint(value, bits, rng).map(uint),
                    DynSolValue::Int(value, _) => mutate_int(value, bits, rng).map(sint),
                    _ => unreachable!(),
                });
                assert!(mutated.iter().all(|value| conforms(&ty, value)), "{ty}");
                assert!(mutated.contains(&target), "never reached {target:?}");
            }
        }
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
            (vec![U256::MAX], vec![I256::MAX], weights(0, 1, 0), vec![8]),
        ] {
            let mut generator = RandomGenerator {
                uint: UintDistribution::Mixed(UintGenerator::new(uints.iter().copied(), mix)),
                int: IntDistribution::Mixed(IntGenerator::new(ints.iter().copied(), mix)),
                ..RandomGenerator::default()
            };
            for bits in widths {
                // Every fitting fixture and both bounds of each type.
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
    #[should_panic(expected = "mixed weights must sum to a nonzero u32")]
    fn mixed_weights_must_not_sum_to_zero() {
        UintGenerator::new([], weights(0, 0, 0));
    }

    #[test]
    #[should_panic(expected = "mixed weights must sum to a nonzero u32")]
    fn mixed_weights_must_not_overflow() {
        IntGenerator::new([], weights(u32::MAX, 1, 0));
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

    #[test]
    fn conforms_and_token_sets_reject_values_outside_their_type() {
        let uint8 = |value: u64| DynSolValue::Uint(U256::from(value), 8);
        let int8 = |value: i64| DynSolValue::Int(int(value), 8);
        let bytes2 = |bytes: &[u8]| DynSolValue::FixedBytes(B256::right_padding_from(bytes), 2);
        let fields = vec![uint8(1), DynSolValue::Address(Address::ZERO)];
        let names = vec!["amount".into(), "owner".into()];
        let cases = [
            ("uint8", uint8(255), true),
            ("uint8", uint8(256), false),
            ("uint8", DynSolValue::Uint(U256::ONE, 16), false),
            ("uint8", DynSolValue::Bool(true), false),
            ("int8", int8(-128), true),
            ("int8", int8(127), true),
            ("int8", int8(128), false),
            ("int8", int8(-129), false),
            ("bytes2", bytes2(&[1]), true),
            ("bytes2", bytes2(&[1, 0, 1]), false),
            (
                "uint8[]",
                DynSolValue::Array(vec![uint8(1), uint8(256)]),
                false,
            ),
            (
                "bool[2]",
                DynSolValue::FixedArray(vec![DynSolValue::Bool(true)]),
                false,
            ),
            ("(uint8,address)", DynSolValue::Tuple(fields.clone()), true),
            (
                "(uint8,address)",
                DynSolValue::Tuple(fields[..1].to_vec()),
                false,
            ),
            (
                "(uint8,address)",
                DynSolValue::CustomStruct {
                    name: "Pair".into(),
                    prop_names: names,
                    tuple: fields,
                },
                true,
            ),
        ];
        for (ty, value, expected) in &cases {
            let ty: DynSolType = ty.parse().unwrap();
            assert_eq!(conforms(&ty, value), *expected, "{ty} {value:?}");
            let mut tokens = TokenSet::default();
            assert_eq!(
                tokens.insert(ty.clone(), value.clone()),
                *expected,
                "{ty} {value:?}"
            );
            assert_eq!(tokens.len(), usize::from(*expected), "{ty} {value:?}");
        }
        let pairs = cases
            .iter()
            .map(|(ty, value, _)| (ty.parse().unwrap(), value.clone()));
        let accepted = cases.iter().filter(|(_, _, expected)| *expected).count();
        assert_eq!(TokenSet::from_pairs(pairs).len(), accepted);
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

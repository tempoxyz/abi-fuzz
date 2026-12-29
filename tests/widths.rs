//! Integer values stay inside their ABI width, and the boundaries of that width
//! stay reachable.

use abi_fuzz::{
    TokenSet, conforms,
    generators::{
        IntDistribution, IntGenerator, MixWeights, UintDistribution, UintGenerator, echidna_int,
        echidna_uint, sampler,
    },
    mutators::{mutate_int, mutate_uint},
};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::{Address, B256, I256, U256};
use rand::{SeedableRng, rngs::StdRng};

const DRAWS: usize = 20_000;
const WIDTHS: [usize; 5] = [8, 16, 64, 128, 256];

fn uint_max(bits: usize) -> U256 {
    U256::MAX >> (256 - bits)
}

fn int_max(bits: usize) -> I256 {
    I256::from_raw(uint_max(bits) >> 1)
}

fn int_min(bits: usize) -> I256 {
    -int_max(bits) - I256::ONE
}

fn int(value: i64) -> I256 {
    I256::try_from(value).unwrap()
}

fn uint_conforms(value: U256, bits: usize) -> bool {
    conforms(&DynSolType::Uint(bits), &DynSolValue::Uint(value, bits))
}

fn int_conforms(value: I256, bits: usize) -> bool {
    conforms(&DynSolType::Int(bits), &DynSolValue::Int(value, bits))
}

/// Every `Some` result of `DRAWS` mutations of `start`.
fn uint_mutations(start: U256, bits: usize, rng: &mut StdRng) -> Vec<U256> {
    (0..DRAWS)
        .filter_map(|_| mutate_uint(start, bits, rng))
        .collect()
}

fn int_mutations(start: I256, bits: usize, rng: &mut StdRng) -> Vec<I256> {
    (0..DRAWS)
        .filter_map(|_| mutate_int(start, bits, rng))
        .collect()
}

#[test]
fn uint_mutations_reach_the_type_max() {
    let mut rng = StdRng::seed_from_u64(1);
    for bits in WIDTHS {
        let max = uint_max(bits);
        let mutated = uint_mutations(max - U256::ONE, bits, &mut rng);
        assert!(
            mutated.iter().all(|&value| uint_conforms(value, bits)),
            "uint{bits}"
        );
        assert!(mutated.contains(&max), "uint{bits} never reached its max");
    }
}

#[test]
fn int_mutations_cross_zero_and_reach_both_bounds() {
    let mut rng = StdRng::seed_from_u64(2);
    for bits in WIDTHS {
        let (min, max) = (int_min(bits), int_max(bits));
        let from_minus_one = int_mutations(I256::MINUS_ONE, bits, &mut rng);
        let near_max = int_mutations(max - I256::ONE, bits, &mut rng);
        let near_min = int_mutations(min + I256::ONE, bits, &mut rng);
        for value in from_minus_one.iter().chain(&near_max).chain(&near_min) {
            assert!(int_conforms(*value, bits), "int{bits}: {value}");
        }
        assert!(
            from_minus_one.iter().any(|value| !value.is_negative()),
            "int{bits} stayed negative"
        );
        assert!(near_max.contains(&max), "int{bits} never reached its max");
        assert!(near_min.contains(&min), "int{bits} never reached its min");
    }
}

#[test]
fn mixed_uint_samples_fit_the_requested_width() {
    let wide = U256::ONE << 200;
    let distribution = UintDistribution::Mixed(UintGenerator::new(
        [wide, U256::from(7)],
        MixWeights::default(),
    ));
    let mut rng = StdRng::seed_from_u64(3);

    let narrow: Vec<_> = (0..DRAWS)
        .map(|_| distribution.sample(8, &mut rng))
        .collect();
    assert!(narrow.iter().all(|&value| value <= uint_max(8)));
    for expected in [U256::ZERO, U256::from(7), uint_max(8)] {
        assert!(
            narrow.contains(&expected),
            "uint8 never produced {expected}"
        );
    }

    let full: Vec<_> = (0..DRAWS)
        .map(|_| distribution.sample(256, &mut rng))
        .collect();
    assert!(full.contains(&wide));
    assert!(full.contains(&U256::MAX));
}

#[test]
fn mixed_int_samples_fit_the_requested_width() {
    let distribution = IntDistribution::Mixed(IntGenerator::new(
        [I256::MIN, int(-3)],
        MixWeights::default(),
    ));
    let mut rng = StdRng::seed_from_u64(4);

    let narrow: Vec<_> = (0..DRAWS)
        .map(|_| distribution.sample(8, &mut rng))
        .collect();
    assert!(narrow.iter().all(|&value| int_conforms(value, 8)));
    for expected in [int(-3), int(-128), int(127)] {
        assert!(narrow.contains(&expected), "int8 never produced {expected}");
    }

    let full: Vec<_> = (0..DRAWS)
        .map(|_| distribution.sample(256, &mut rng))
        .collect();
    assert!(full.contains(&I256::MIN));
}

#[test]
fn fixture_draws_without_a_fitting_fixture_fall_back_to_random_values() {
    let fixtures_only = MixWeights {
        edge: 0,
        fixtures: 1,
        random: 0,
    };
    let uints = UintGenerator::new([U256::MAX], fixtures_only);
    let ints = IntGenerator::new([I256::MAX], fixtures_only);
    let mut rng = StdRng::seed_from_u64(5);
    for _ in 0..DRAWS {
        assert!(uints.next(8, &mut rng) <= uint_max(8));
        assert!(int_conforms(ints.next(8, &mut rng), 8));
    }
}

#[test]
#[should_panic(expected = "mixed weights must sum to a nonzero u32")]
fn mixed_weights_must_not_sum_to_zero() {
    let weights = MixWeights {
        edge: 0,
        fixtures: 0,
        random: 0,
    };
    UintGenerator::new([], weights);
}

#[test]
#[should_panic(expected = "mixed weights must sum to a nonzero u32")]
fn mixed_weights_must_not_overflow() {
    let weights = MixWeights {
        edge: u32::MAX,
        fixtures: 1,
        random: 0,
    };
    IntGenerator::new([], weights);
}

#[test]
fn int_log_uniform_reaches_min_and_draws_zero_like_minus_one() {
    let mut rng = StdRng::seed_from_u64(6);
    let values: Vec<_> = (0..DRAWS)
        .map(|_| sampler::sample_int_log_uniform(8, &mut rng))
        .collect();
    assert!(values.iter().all(|&value| int_conforms(value, 8)));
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
fn samplers_conform_at_every_width() {
    let mut rng = StdRng::seed_from_u64(7);
    for bits in (8..=256).step_by(8) {
        for _ in 0..200 {
            assert!(uint_conforms(sampler::sample_uint(bits, &mut rng), bits));
            assert!(uint_conforms(
                sampler::sample_uint_log_uniform(bits, &mut rng),
                bits
            ));
            assert!(uint_conforms(echidna_uint(bits, &mut rng), bits));
            assert!(int_conforms(sampler::sample_int(bits, &mut rng), bits));
            assert!(int_conforms(
                sampler::sample_int_log_uniform(bits, &mut rng),
                bits
            ));
            assert!(int_conforms(echidna_int(bits, &mut rng), bits));
        }
    }
}

#[test]
fn conforms_checks_ranges_padding_and_shape() {
    let uint8 = DynSolType::Uint(8);
    let int8 = DynSolType::Int(8);
    let mut padded = B256::ZERO;
    padded[0] = 1;
    let mut dirty = padded;
    dirty[2] = 1;
    let pair = DynSolType::Tuple(vec![uint8.clone(), DynSolType::Address]);
    let fields = vec![
        DynSolValue::Uint(U256::from(1), 8),
        DynSolValue::Address(Address::ZERO),
    ];

    let cases = [
        (&uint8, DynSolValue::Uint(U256::from(255), 8), true),
        (&uint8, DynSolValue::Uint(U256::from(256), 8), false),
        (&uint8, DynSolValue::Uint(U256::from(1), 16), false),
        (&int8, DynSolValue::Int(int(-128), 8), true),
        (&int8, DynSolValue::Int(int(127), 8), true),
        (&int8, DynSolValue::Int(int(128), 8), false),
        (&int8, DynSolValue::Int(int(-129), 8), false),
        (&uint8, DynSolValue::Bool(true), false),
        (
            &DynSolType::FixedBytes(2),
            DynSolValue::FixedBytes(padded, 2),
            true,
        ),
        (
            &DynSolType::FixedBytes(2),
            DynSolValue::FixedBytes(dirty, 2),
            false,
        ),
        (
            &DynSolType::Array(Box::new(uint8.clone())),
            DynSolValue::Array(vec![
                DynSolValue::Uint(U256::from(1), 8),
                DynSolValue::Uint(U256::from(256), 8),
            ]),
            false,
        ),
        (
            &DynSolType::FixedArray(Box::new(DynSolType::Bool), 2),
            DynSolValue::FixedArray(vec![DynSolValue::Bool(true)]),
            false,
        ),
        (&pair, DynSolValue::Tuple(fields.clone()), true),
        (&pair, DynSolValue::Tuple(fields[..1].to_vec()), false),
        (
            &pair,
            DynSolValue::CustomStruct {
                name: "Pair".into(),
                prop_names: vec!["amount".into(), "owner".into()],
                tuple: fields,
            },
            true,
        ),
    ];
    for (ty, value, expected) in cases {
        assert_eq!(conforms(ty, &value), expected, "{ty} {value:?}");
    }
}

#[test]
fn token_sets_reject_values_outside_their_type() {
    let mut tokens = TokenSet::default();
    assert!(!tokens.insert(DynSolType::Uint(8), DynSolValue::Uint(U256::from(256), 8)));
    assert!(tokens.is_empty());
    assert!(tokens.insert(DynSolType::Uint(8), DynSolValue::Uint(U256::from(255), 8)));
    assert_eq!(tokens.len(), 1);

    let tokens = TokenSet::from_pairs([
        (DynSolType::Int(8), DynSolValue::Int(int(128), 8)),
        (DynSolType::Bool, DynSolValue::Bool(true)),
    ]);
    assert_eq!(tokens.len(), 1);
}

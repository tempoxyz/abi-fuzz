//! Demonstrates the entire crate surface: trait impls + composition.
//!
//! The minimal core does not ship a havoc/dictionary/weighted generator. Users add
//! whichever they want by implementing the two traits — no plug-in or feature
//! gate required. The two custom impls below (`BoundaryUint`, `RegenerateMutator`)
//! are roughly 30 LOC each and live entirely in user code.

use abi_fuzz::{Call, Generator, Mutator, generators::RandomGenerator, mutators::ScheduledMutator};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_json_abi::Function;
use alloy_primitives::U256;
use rand::{Rng, RngCore, SeedableRng, rngs::StdRng};

fn call() -> Call<()> {
    Call::new(
        (),
        Function::parse("transfer(address,uint256,bytes)").unwrap(),
    )
    .unwrap()
}

#[test]
fn baseline_random() {
    let mut rng = StdRng::seed_from_u64(0);
    let call = call();
    let cd = call.encode(&call.generate_args(&mut RandomGenerator::default(), &mut rng));
    assert_eq!(cd.unwrap()[..4], call.selector());
}

// ── User-defined: a uint generator biased toward 0 / U256::MAX boundaries ─────
struct BoundaryUint(RandomGenerator);

impl Generator for BoundaryUint {
    fn generate(&mut self, ty: &DynSolType, rng: &mut dyn RngCore) -> DynSolValue {
        if let DynSolType::Uint(n) = ty {
            // 20% chance of returning a boundary value.
            if rng.random_bool(0.2) {
                let v = if rng.random() {
                    U256::ZERO
                } else {
                    (U256::from(1) << *n) - U256::from(1)
                };
                return DynSolValue::Uint(v, *n);
            }
        }
        // Delegate everything else to the wrapped RandomGenerator.
        self.0.generate(ty, rng)
    }
}

#[test]
fn user_extends_generator() {
    let mut rng = StdRng::seed_from_u64(1);
    let call = call();
    let mut generator = BoundaryUint(RandomGenerator::default());
    let boundaries = (0..100)
        .filter(|_| {
            let args = call.generate_args(&mut generator, &mut rng);
            matches!(args.as_tuple().unwrap()[1], DynSolValue::Uint(v, _) if v.is_zero() || v == U256::MAX)
        })
        .count();
    assert!(boundaries > 5, "{boundaries}");
}

// ── User-defined: throw away the value, sample a fresh one ────────────────────
struct Regenerate(RandomGenerator);

impl Mutator for Regenerate {
    fn mutate(&mut self, ty: &DynSolType, value: &mut DynSolValue, rng: &mut dyn RngCore) -> bool {
        *value = self.0.generate(ty, rng);
        true
    }
}

#[test]
fn user_composes_mutators() {
    let mut rng = StdRng::seed_from_u64(2);

    // Compose two user-defined mutators with the built-in scheduler.
    let mut mutator = ScheduledMutator {
        stages: vec![Box::new(Regenerate(RandomGenerator::default()))],
        rounds: 1..=3,
    };

    let call = call();
    let mut current = call.generate_args(&mut RandomGenerator::default(), &mut rng);
    for _ in 0..5 {
        assert!(mutator.mutate(call.params(), &mut current, &mut rng));
    }
}

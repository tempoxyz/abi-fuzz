//! Share a typed dictionary between a generator and a subtree mutator.
//! Run with `cargo run --example tokens`.

use abi_fuzz::{
    Generator, Mutator, TokenSet,
    generators::{IntDistribution, RandomGenerator, UintDistribution},
    mutators::SpliceMutator,
};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::{Address, U256};
use rand::SeedableRng;
use rand_chacha::ChaCha12Rng;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tokens = TokenSet::from_pairs([
        (
            DynSolType::Uint(256),
            DynSolValue::Uint(U256::from(1_000), 256),
        ),
        (DynSolType::Uint(256), DynSolValue::Uint(U256::MAX, 256)),
        (
            DynSolType::Address,
            DynSolValue::Address(Address::repeat_byte(0xde)),
        ),
    ]);
    let mut generator = RandomGenerator {
        dict: &tokens,
        dict_bias: 60,
        max_array_len: 4,
        max_bytes_len: 8,
        int: IntDistribution::Uniform,
        uint: UintDistribution::Uniform,
    };
    let mut mutator = SpliceMutator::new(&tokens);
    let mut rng = ChaCha12Rng::seed_from_u64(7);
    let ty: DynSolType = "(uint256,address)".parse()?;
    let initial = generator.generate(&ty, &mut rng);
    let mutated = mutator.mutate(&ty, initial.clone(), &mut rng);
    assert!(initial.matches(&ty) && mutated.matches(&ty));
    println!("generated: {initial:?}");
    println!("mutated:   {mutated:?}");
    Ok(())
}

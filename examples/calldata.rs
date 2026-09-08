//! Generate, mutate, and decode a function call using the library.
//! Run with `cargo run --example calldata`.

use abi_fuzz::{
    Generator,
    generators::RandomGenerator,
    mutators::{AbiMutator, RecursiveMutator},
};
use alloy_dyn_abi::JsonAbiExt;
use alloy_json_abi::Function;
use rand::SeedableRng;
use rand_chacha::ChaCha12Rng;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let function = Function::parse("transfer(address,uint256)")?;
    let mut rng = ChaCha12Rng::seed_from_u64(42);
    let mut generator = RandomGenerator::default();
    let generated = generator.generate_calldata(&function, &mut rng);
    let mut mutator = AbiMutator::new(RecursiveMutator::new(generator));
    let mutated = mutator.mutate_calldata(&function, &generated, &mut rng)?;
    let args = function.abi_decode_input(&mutated[4..])?;
    println!("generated: {generated}");
    println!("mutated:   {mutated}");
    println!("arguments: {args:?}");
    Ok(())
}

//! Echidna-style constant expansion as a [`Dictionary`] decorator.
//!
//! [`NeighborhoodExpander`] wraps a dictionary of harvested constants, such as a [`TokenSet`],
//! and widens it the way Echidna's `enhanceConstants` does: an integer constant `n` is also
//! offered as `n ± 1..=3` at every width it fits, and a `bytes` or `string` constant as a
//! zero-padded `bytesN`. Integer constants are kept as `uint256` and `int256` words.
//!
//! Run: `cargo run --example tokens`.

use abi_fuzz::{
    Dictionary, Generator, Mutator, TokenSet, conforms,
    generators::{IntDistribution, RandomGenerator, UintDistribution},
    mutators::{NoHook, RecursiveMutator, ScheduledMutator, SpliceMutator},
};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::{Address, B256, I256, U256};
use rand::{Rng, RngCore, SeedableRng};
use rand_chacha::ChaCha12Rng;
use std::sync::Arc;

/// Offers the constants of its dictionary, and on a miss a value derived from a related one.
pub struct NeighborhoodExpander<D>(pub D);

impl<D: Dictionary> Dictionary for NeighborhoodExpander<D> {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        if let Some(hit) = self.0.sample(ty, rng) {
            return Some(hit);
        }
        let delta = U256::from(rng.random_range(1..=3u8));
        let value = match *ty {
            DynSolType::Uint(bits) => {
                let seed = self.0.sample(&DynSolType::Uint(256), rng)?.as_uint()?.0;
                let near = if rng.random() {
                    seed.saturating_add(delta)
                } else {
                    seed.saturating_sub(delta)
                };
                DynSolValue::Uint(near, bits)
            }
            DynSolType::Int(bits) => {
                let seed = self.0.sample(&DynSolType::Int(256), rng)?.as_int()?.0;
                let delta = I256::from_raw(delta);
                let near = if rng.random() {
                    seed.saturating_add(delta)
                } else {
                    seed.saturating_sub(delta)
                };
                DynSolValue::Int(near, bits)
            }
            DynSolType::FixedBytes(len) => {
                let seed = self
                    .0
                    .sample(&DynSolType::Bytes, rng)
                    .or_else(|| self.0.sample(&DynSolType::String, rng))?;
                let bytes = seed.as_bytes().or(seed.as_str().map(str::as_bytes))?;
                DynSolValue::FixedBytes(
                    B256::right_padding_from(&bytes[..bytes.len().min(len)]),
                    len,
                )
            }
            _ => return None,
        };
        // Constants too wide for the requested type are skipped.
        conforms(ty, &value).then_some(value)
    }
}

fn main() {
    let mut tokens = TokenSet::default();
    for (ty, value) in [
        (
            DynSolType::Uint(256),
            DynSolValue::Uint(U256::from(1_000), 256),
        ),
        (DynSolType::Uint(256), DynSolValue::Uint(U256::MAX, 256)),
        (DynSolType::Address, Address::repeat_byte(0xde).into()),
        (DynSolType::Bytes, DynSolValue::Bytes(b"deadbeef".to_vec())),
        (DynSolType::String, DynSolValue::String("ERC20".to_owned())),
    ] {
        assert!(tokens.insert(ty, value));
    }
    let dict = Arc::new(NeighborhoodExpander(tokens));
    let mut rng = ChaCha12Rng::from_seed([7; 32]);
    for ty in [DynSolType::Uint(64), DynSolType::FixedBytes(20)] {
        for _ in 0..3 {
            println!("expanded {ty}: {:?}", dict.sample(&ty, &mut rng));
        }
    }

    let mut generator = RandomGenerator {
        max_array_len: 32,
        max_bytes_len: 32,
        int: IntDistribution::default(),
        uint: UintDistribution::default(),
        dict: dict.clone(),
        dict_bias: 60,
    };
    let ty: DynSolType = "(uint256,address,bytes)".parse().unwrap();
    let mut value = generator.generate(&ty, &mut rng);
    println!("\ndictionary-biased value: {value:?}");

    let mut mutator = ScheduledMutator {
        stages: vec![
            Box::new(SpliceMutator::new(dict)),
            Box::new(RecursiveMutator::new(generator, NoHook)),
        ],
        rounds: 1..=3,
    };
    for step in 0..5 {
        let wrote = mutator.mutate(&ty, &mut value, &mut rng);
        println!("step {step} (wrote: {wrote}): {value:?}");
    }
}

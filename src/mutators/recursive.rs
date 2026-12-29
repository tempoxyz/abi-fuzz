//! Recursive type-driven [`Mutator`] for [`DynSolValue`].
//!
//! [`RecursiveMutator`] walks the value tree, mutates primitives with the matching leaf mutation
//! and occasionally regenerates them from its [`Generator`]. Callers plug in their own policy
//! through its hook, e.g. foundry's sender filters and dictionary addresses, at any depth.

use crate::{
    Generator, Mutator,
    mutators::{
        mutate_address, mutate_bytes, mutate_fixed_bytes, mutate_function, mutate_int,
        mutate_string, mutate_uint,
        seq::{ListMutation, ListMutator, SeqContext, SeqMutator},
    },
};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use rand::{Rng, RngCore, seq::IteratorRandom};
use std::convert::Infallible;

/// Default [`RecursiveMutator::max_dyn_len`], foundry's historical `MAX_ARRAY_LEN`.
pub const DEFAULT_MAX_DYN_LEN: usize = 256;

const REGENERATE_ONE_IN: u32 = 8;

/// The default list weights without interleave, which needs a donor.
const ARRAY_MUTATION_WEIGHTS: &[(ListMutation, u32)] = &[
    (ListMutation::Splice, 100),
    (ListMutation::Repeat, 500),
    (ListMutation::Prefix, 300),
    (ListMutation::Suffix, 500),
    (ListMutation::Item, 300),
    (ListMutation::Swap, 500),
    (ListMutation::Delete, 500),
];

/// Mutates one random node of a [`DynSolValue`] tree in place, trying `hook` first at each node.
///
/// - A tuple, struct or fixed array mutates one random child, or returns `false` if childless.
/// - An empty array grows by one element unless `max_dyn_len` is 0; others take one list edit.
/// - One leaf visit in eight regenerates it from `generator`, which a dictionary can bias.
/// - A value whose shape does not match its type is regenerated from `generator`.
#[derive(Debug)]
pub struct RecursiveMutator<G, H = NoHook> {
    /// Source of fresh values for regeneration and array growth.
    pub generator: G,
    /// Tried first at every node the mutation visits.
    pub hook: H,
    /// Length edits never grow arrays, `bytes` or strings past; `generator` bounds fresh values.
    pub max_dyn_len: usize,
}

impl<G, H> RecursiveMutator<G, H> {
    /// New mutator with the given generator and hook and the default length cap.
    pub fn new(generator: G, hook: H) -> Self {
        Self {
            generator,
            hook,
            max_dyn_len: DEFAULT_MAX_DYN_LEN,
        }
    }
}

impl<G: Generator, H: Mutator> Mutator for RecursiveMutator<G, H> {
    fn mutate(&mut self, ty: &DynSolType, value: &mut DynSolValue, rng: &mut dyn RngCore) -> bool {
        if self.hook.mutate(ty, value, rng) {
            return true;
        }
        match (ty, &mut *value) {
            (DynSolType::Array(elem_ty), DynSolValue::Array(values)) => {
                if values.is_empty() && self.max_dyn_len > 0 {
                    values.push(self.generator.generate(elem_ty, rng));
                    return true;
                }
                let mut ctx = ArrayContext {
                    mutator: self,
                    elem_ty,
                    rng,
                };
                let Ok(edit) =
                    ListMutator::new(ARRAY_MUTATION_WEIGHTS).mutate_sequence(values, &mut ctx);
                if edit.is_some() {
                    values.truncate(self.max_dyn_len);
                }
                return edit.is_some();
            }
            (DynSolType::FixedArray(elem_ty, len), DynSolValue::FixedArray(values))
                if values.len() == *len =>
            {
                return values
                    .iter_mut()
                    .choose(rng)
                    .is_some_and(|value| self.mutate(elem_ty, value, rng));
            }
            (
                DynSolType::Tuple(types) | DynSolType::CustomStruct { tuple: types, .. },
                DynSolValue::Tuple(values) | DynSolValue::CustomStruct { tuple: values, .. },
            ) if values.len() == types.len() => {
                return values
                    .iter_mut()
                    .zip(types)
                    .choose(rng)
                    .is_some_and(|(value, ty)| self.mutate(ty, value, rng));
            }
            _ if rng.random_ratio(1, REGENERATE_ONE_IN) => {
                *value = self.generator.generate(ty, rng);
            }
            (DynSolType::Bool, DynSolValue::Bool(b)) => *b = !*b,
            (DynSolType::Uint(bits), DynSolValue::Uint(uint, size)) if size == bits => {
                *uint = mutate_uint(*uint, *bits, rng);
            }
            (DynSolType::Int(bits), DynSolValue::Int(int, size)) if size == bits => {
                *int = mutate_int(*int, *bits, rng);
            }
            (DynSolType::Address, DynSolValue::Address(address)) => {
                *address = mutate_address(*address, rng);
            }
            (DynSolType::FixedBytes(len), DynSolValue::FixedBytes(word, size)) if size == len => {
                *word = mutate_fixed_bytes(*word, *len, rng);
            }
            (DynSolType::Function, DynSolValue::Function(function)) => {
                *function = mutate_function(*function, rng);
            }
            (DynSolType::Bytes, DynSolValue::Bytes(bytes)) => {
                return mutate_bytes(bytes, self.max_dyn_len, rng);
            }
            (DynSolType::String, DynSolValue::String(string)) => {
                return mutate_string(string, self.max_dyn_len, rng);
            }
            // The shape of `value` does not match `ty`.
            _ => *value = self.generator.generate(ty, rng),
        }
        true
    }
}

/// A [`Mutator`] that never mutates, for a [`RecursiveMutator`] without a hook.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHook;

impl Mutator for NoHook {
    fn mutate(&mut self, _: &DynSolType, _: &mut DynSolValue, _: &mut dyn RngCore) -> bool {
        false
    }
}

struct ArrayContext<'a, G, H> {
    mutator: &'a mut RecursiveMutator<G, H>,
    elem_ty: &'a DynSolType,
    rng: &'a mut dyn RngCore,
}

impl<G: Generator, H: Mutator> SeqContext for ArrayContext<'_, G, H> {
    type Item = DynSolValue;
    type Error = Infallible;
    type Batch = [DynSolValue; 1];

    fn rng(&mut self) -> impl RngCore + '_ {
        &mut *self.rng
    }

    fn fresh(&mut self, _: &[DynSolValue]) -> Result<Self::Batch, Infallible> {
        Ok([self.mutator.generator.generate(self.elem_ty, self.rng)])
    }

    fn mutate_item(
        &mut self,
        _: &[DynSolValue],
        item: &mut DynSolValue,
    ) -> Result<bool, Infallible> {
        Ok(self.mutator.mutate(self.elem_ty, item, self.rng))
    }
}

#[cfg(test)]
mod tests {
    use super::{NoHook, RecursiveMutator};
    use crate::{Generator, Mutator, conforms, generators::RandomGenerator};
    use alloy_dyn_abi::{DynSolType, DynSolValue};
    use alloy_primitives::{Address, U256};
    use rand::{RngCore, SeedableRng, rngs::StdRng};
    use test_case::test_case;

    const ROUNDS: usize = 500;

    fn unit() -> DynSolValue {
        DynSolValue::Tuple(vec![])
    }

    #[test]
    fn mutations_conform_change_and_report_writes() {
        let mut rng = StdRng::seed_from_u64(0);
        let mut mutator = RecursiveMutator::new(RandomGenerator::default(), NoHook);
        let ty: DynSolType = "(uint8,int256,address,bool,bytes,string,bytes3,function,uint16[],(int8,bytes2)[2],(bool,address[])[])"
            .parse()
            .unwrap();
        let mut value = mutator.generator.generate(&ty, &mut rng);
        let mut changes = 0;
        for _ in 0..ROUNDS {
            let before = value.clone();
            let wrote = mutator.mutate(&ty, &mut value, &mut rng);
            assert!(conforms(&ty, &value), "{value:?}");
            assert!(wrote || value == before, "{before:?} -> {value:?}");
            changes += usize::from(value != before);
        }
        assert!(changes > ROUNDS / 2, "{changes} changes");
    }

    #[test]
    fn hook_takes_over_nested_values() {
        const SENTINEL: Address = Address::repeat_byte(0x5e);

        struct Sentinel;

        impl Mutator for Sentinel {
            fn mutate(
                &mut self,
                ty: &DynSolType,
                value: &mut DynSolValue,
                _: &mut dyn RngCore,
            ) -> bool {
                if *ty != DynSolType::Address {
                    return false;
                }
                *value = SENTINEL.into();
                true
            }
        }

        let mut rng = StdRng::seed_from_u64(1);
        let mut mutator = RecursiveMutator::new(RandomGenerator::default(), Sentinel);
        let ty: DynSolType = "(bool,(address,uint256)[2])".parse().unwrap();
        let pair = DynSolValue::Tuple(vec![SENTINEL.into(), DynSolValue::Uint(U256::ZERO, 256)]);
        let mut value =
            DynSolValue::Tuple(vec![false.into(), DynSolValue::FixedArray(vec![pair; 2])]);
        for _ in 0..ROUNDS {
            mutator.mutate(&ty, &mut value, &mut rng);
            for pair in value.as_tuple().unwrap()[1].as_fixed_seq().unwrap() {
                assert_eq!(pair.as_tuple().unwrap()[0].as_address(), Some(SENTINEL));
            }
        }
    }

    #[test]
    fn single_element_arrays_can_become_empty() {
        let mut rng = StdRng::seed_from_u64(3);
        let mut mutator = RecursiveMutator::new(RandomGenerator::default(), NoHook);
        let ty: DynSolType = "bool[]".parse().unwrap();
        assert!((0..ROUNDS).any(|_| {
            let mut value = DynSolValue::Array(vec![true.into()]);
            mutator.mutate(&ty, &mut value, &mut rng) && value == DynSolValue::Array(vec![])
        }));
    }

    #[test_case("bool[]", DynSolValue::Array(vec![]), 1 => true; "empty array grows")]
    #[test_case("bool[]", DynSolValue::Array(vec![]), 0 => false; "empty array at zero cap")]
    #[test_case("(())", DynSolValue::Tuple(vec![unit()]), 1 => false; "childless child")]
    #[test_case("uint8", DynSolValue::Uint(U256::ZERO, 16), 1 => true; "uint width")]
    fn empty_values_and_shape_mismatches(ty: &str, value: DynSolValue, max_dyn_len: usize) -> bool {
        let ty: DynSolType = ty.parse().unwrap();
        let mut mutator = RecursiveMutator {
            max_dyn_len,
            ..RecursiveMutator::new(RandomGenerator::default(), NoHook)
        };
        let mut mutated = value.clone();
        let wrote = mutator.mutate(&ty, &mut mutated, &mut StdRng::seed_from_u64(2));
        assert!(conforms(&ty, &mutated), "{mutated:?}");
        assert_eq!(mutated != value, wrote, "{mutated:?}");
        wrote
    }
}

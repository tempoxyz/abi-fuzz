//! Recursive type-driven [`Mutator`] for [`DynSolValue`].
//!
//! [`RecursiveMutator`] mutates one random node of a value tree in place. Its
//! hook can take over at any node the mutation visits, e.g. to draw nested
//! addresses from known senders.

use crate::{
    Generator, Mutator,
    mutators::{
        mutate_address, mutate_bytes, mutate_fixed_bytes, mutate_function, mutate_int,
        mutate_string, mutate_uint,
        seq::{ListMutator, SeqContext, SeqMutator},
    },
};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use rand::{Rng, RngCore, seq::IteratorRandom};
use std::convert::Infallible;

/// Default cap on `Array` growth — matches foundry's historical `MAX_ARRAY_LEN`.
pub const DEFAULT_MAX_ARRAY_LEN: usize = 256;

/// Default cap on `bytes` and `string` growth.
pub const DEFAULT_MAX_BYTES_LEN: usize = 256;

/// One in this many leaf mutations regenerates the leaf. Foundry regenerates
/// about one in seven numeric mutations.
const REGENERATE_ONE_IN: u32 = 8;

/// Mutates one random node of a [`DynSolValue`] tree in place.
///
/// Each call walks from the root towards one random node. At every node on the
/// way it first calls `hook`, and stops there if the hook returns `true`.
/// Otherwise:
///
/// - A tuple, struct or fixed array passes the mutation to one random child, and
///   returns `false` if it has none.
/// - An empty dynamic array grows by one fresh element unless `max_array_len` is
///   zero. Otherwise the array takes one weighted list edit, which may mutate one
///   element, and is cut to `max_array_len` if the edit applied.
/// - A leaf is replaced with a fresh value from `generator` one time in eight,
///   which lets a dictionary-biased generator inject known values at any depth.
///   Otherwise a `bool` flips and other leaves take the matching leaf mutation,
///   such as [`mutate_uint`](crate::mutators::mutate_uint), with `bytes` and
///   `string` capped at `max_bytes_len`.
/// - A value whose shape does not match its type is replaced with a fresh value
///   from `generator`.
#[derive(Debug)]
pub struct RecursiveMutator<G, H = NoHook> {
    /// Source of fresh values for regeneration and array growth.
    pub generator: G,
    /// Tried first at every node the mutation visits.
    pub hook: H,
    /// Maximum length after mutating a dynamic array.
    pub max_array_len: usize,
    /// Maximum length a `bytes` or `string` value grows to.
    pub max_bytes_len: usize,
}

impl<G, H> RecursiveMutator<G, H> {
    /// New mutator with the given generator and hook and the default length caps.
    pub fn new(generator: G, hook: H) -> Self {
        Self {
            generator,
            hook,
            max_array_len: DEFAULT_MAX_ARRAY_LEN,
            max_bytes_len: DEFAULT_MAX_BYTES_LEN,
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
                if values.is_empty() && self.max_array_len > 0 {
                    values.push(self.generator.generate(elem_ty, rng));
                    return true;
                }
                let mut ctx = ArrayContext {
                    mutator: self,
                    elem_ty,
                    rng,
                };
                let Ok(edit) = ListMutator::default().mutate_sequence(values, &mut ctx);
                if edit.is_some() {
                    values.truncate(self.max_array_len);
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
            // Arms that do not return fall through to regeneration.
            _ if rng.random_ratio(1, REGENERATE_ONE_IN) => {}
            (DynSolType::Bool, DynSolValue::Bool(b)) => {
                *b = !*b;
                return true;
            }
            (DynSolType::Uint(bits), DynSolValue::Uint(uint, size)) if size == bits => {
                *uint = mutate_uint(*uint, *bits, rng);
                return true;
            }
            (DynSolType::Int(bits), DynSolValue::Int(int, size)) if size == bits => {
                *int = mutate_int(*int, *bits, rng);
                return true;
            }
            (DynSolType::Address, DynSolValue::Address(address)) => {
                *address = mutate_address(*address, rng);
                return true;
            }
            (DynSolType::FixedBytes(len), DynSolValue::FixedBytes(word, size)) if size == len => {
                *word = mutate_fixed_bytes(*word, *len, rng);
                return true;
            }
            (DynSolType::Function, DynSolValue::Function(function)) => {
                *function = mutate_function(*function, rng);
                return true;
            }
            (DynSolType::Bytes, DynSolValue::Bytes(bytes)) => {
                return mutate_bytes(bytes, self.max_bytes_len, rng);
            }
            (DynSolType::String, DynSolValue::String(string)) => {
                return mutate_string(string, self.max_bytes_len, rng);
            }
            // The shape of `value` does not match `ty`.
            _ => {}
        }
        *value = self.generator.generate(ty, rng);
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
    use crate::{
        Generator, Mutator, TokenSet, conforms,
        generators::{IntDistribution, RandomGenerator, UintDistribution},
    };
    use alloy_dyn_abi::{DynSolType, DynSolValue};
    use alloy_primitives::{Address, B256, I256, U256};
    use rand::{RngCore, SeedableRng, rngs::StdRng};

    const ROUNDS: usize = 500;

    #[test]
    fn mutations_conform_and_false_leaves_the_value_untouched() {
        const MAX_BYTES_LEN: usize = 8;
        let mut rng = StdRng::seed_from_u64(0);
        let generator = RandomGenerator {
            max_bytes_len: MAX_BYTES_LEN,
            ..RandomGenerator::default()
        };
        let mut mutator = RecursiveMutator {
            max_bytes_len: MAX_BYTES_LEN,
            ..RecursiveMutator::new(generator, NoHook)
        };
        // Leaves always have a mutation, so only composites may return `false`.
        for (ty, leaf) in [
            (
                "(uint8,int256,address,bool,bytes,string,bytes3,function,uint16[],(int8,bytes2)[2],(bool,address[])[])",
                false,
            ),
            ("bool", true),
            ("int8", true),
            ("uint256", true),
            ("bytes32", true),
            ("bytes", true),
            ("string", true),
        ] {
            let ty: DynSolType = ty.parse().unwrap();
            let mut value = mutator.generator.generate(&ty, &mut rng);
            for _ in 0..ROUNDS {
                let before = value.clone();
                let mutated = mutator.mutate(&ty, &mut value, &mut rng);
                assert!(conforms(&ty, &value), "{ty}: {value:?}");
                assert!(
                    value
                        .as_bytes()
                        .is_none_or(|bytes| bytes.len() <= MAX_BYTES_LEN)
                );
                assert!(
                    mutated || (!leaf && value == before),
                    "{ty}: {before:?} -> {value:?}"
                );
            }
        }
    }

    #[test]
    fn hook_and_regeneration_reach_nested_values() {
        const FRESH: Address = Address::repeat_byte(0xf0);
        const SENTINEL: Address = Address::repeat_byte(0x5e);

        struct Sentinel;

        impl Mutator for Sentinel {
            fn mutate(
                &mut self,
                _: &DynSolType,
                value: &mut DynSolValue,
                _: &mut dyn RngCore,
            ) -> bool {
                let DynSolValue::Address(address) = value else {
                    return false;
                };
                *address = SENTINEL;
                true
            }
        }

        fn leaves(value: &DynSolValue) -> Vec<&DynSolValue> {
            match value {
                DynSolValue::Tuple(values)
                | DynSolValue::Array(values)
                | DynSolValue::FixedArray(values) => values.iter().flat_map(leaves).collect(),
                leaf => vec![leaf],
            }
        }

        let mut rng = StdRng::seed_from_u64(1);
        let known = DynSolValue::Uint(U256::from_limbs([7; 4]), 256);
        let generator = RandomGenerator {
            max_array_len: 4,
            max_bytes_len: 0,
            int: IntDistribution::Uniform,
            uint: UintDistribution::Uniform,
            dict: TokenSet::from_pairs([
                (DynSolType::Address, DynSolValue::Address(FRESH)),
                (DynSolType::Uint(256), known.clone()),
            ]),
            dict_bias: 100,
        };
        let mut mutator = RecursiveMutator::new(generator, Sentinel);
        // No dynamic array holds a `uint256`, so only leaf regeneration writes `known`.
        let ty: DynSolType = "(bool,address[],(uint256,address[2])[2])".parse().unwrap();
        let mut value = RandomGenerator::default().generate(&ty, &mut rng);
        // The built-in address mutation would write any other address.
        let allowed: Vec<_> = leaves(&value)
            .into_iter()
            .filter_map(DynSolValue::as_address)
            .chain([FRESH, SENTINEL])
            .collect();
        let (mut hooked, mut regenerated) = (false, false);
        for _ in 0..ROUNDS {
            mutator.mutate(&ty, &mut value, &mut rng);
            for leaf in leaves(&value) {
                if let Some(address) = leaf.as_address() {
                    assert!(allowed.contains(&address), "{value:?}");
                    hooked |= address == SENTINEL;
                }
                regenerated |= *leaf == known;
            }
        }
        assert!(hooked && regenerated, "{hooked} {regenerated}");
    }

    #[test]
    fn empty_values_and_shape_mismatches() {
        let mut rng = StdRng::seed_from_u64(2);
        let bool = DynSolValue::Bool;
        let unit = || DynSolValue::Tuple(vec![]);
        for (ty, value, max_array_len, writes) in [
            ("bool[]", DynSolValue::Array(vec![]), 1, true),
            ("bool[]", DynSolValue::Array(vec![]), 0, false),
            // The chosen child has no child to mutate.
            ("(())", DynSolValue::Tuple(vec![unit()]), 1, false),
            (
                "()[2]",
                DynSolValue::FixedArray(vec![unit(), unit()]),
                1,
                false,
            ),
            // Shape mismatches are regenerated.
            ("bool[]", bool(true), 1, true),
            ("uint8", bool(true), 1, true),
            ("uint8", DynSolValue::Uint(U256::ZERO, 16), 1, true),
            ("int8", DynSolValue::Int(I256::ZERO, 16), 1, true),
            ("bytes2", DynSolValue::FixedBytes(B256::ZERO, 3), 1, true),
            (
                "bool[2]",
                DynSolValue::FixedArray(vec![bool(true)]),
                1,
                true,
            ),
            ("(bool,bool)", DynSolValue::Tuple(vec![bool(true)]), 1, true),
        ] {
            let ty: DynSolType = ty.parse().unwrap();
            let mut mutator = RecursiveMutator {
                max_array_len,
                ..RecursiveMutator::new(RandomGenerator::default(), NoHook)
            };
            let mut mutated = value.clone();
            assert_eq!(
                mutator.mutate(&ty, &mut mutated, &mut rng),
                writes,
                "{ty}: {value:?}"
            );
            assert!(conforms(&ty, &mutated), "{ty}: {mutated:?}");
            assert_eq!(mutated != value, writes, "{ty}: {value:?} -> {mutated:?}");
        }
    }

    #[test]
    fn arrays_over_the_cap_are_cut_only_when_an_edit_applies() {
        let mut rng = StdRng::seed_from_u64(3);
        let mut mutator = RecursiveMutator {
            max_array_len: 1,
            ..RecursiveMutator::new(RandomGenerator::default(), NoHook)
        };
        // A `()` element never mutates, so picking one applies no edit.
        let ty: DynSolType = "()[]".parse().unwrap();
        let value = DynSolValue::Array(vec![DynSolValue::Tuple(vec![]); 3]);
        let mut skipped = 0;
        for _ in 0..64 {
            let mut mutated = value.clone();
            if mutator.mutate(&ty, &mut mutated, &mut rng) {
                assert!(mutated.as_array().is_some_and(|values| values.len() <= 1));
            } else {
                assert_eq!(mutated, value);
                skipped += 1;
            }
        }
        assert!(skipped > 0);
    }
}

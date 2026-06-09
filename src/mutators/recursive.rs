//! Recursive type-driven [`Mutator`] for [`DynSolValue`].
//!
//! [`RecursiveMutator`] dispatches one of the byte-level mutators in
//! [`crate::mutators`] per primitive type, and recurses into compound shapes
//! (`Tuple`, `Array`, `FixedArray`, `CustomStruct`). When the per-type pick
//! resolves to "no-op" (or the type has no specialised mutator — e.g. `String`),
//! it falls back to splicing in a fresh value drawn from the supplied
//! [`Generator`].
//!
//! Address handling is intentionally minimal: only the byte-level mutators are
//! used. There is no dictionary bias and no sender-filter awareness — those
//! belong to the caller (e.g. foundry wraps this mutator and intercepts
//! top-level `Address` values to apply its own dict/sender-aware logic).
//!
//! TODO: sender filtering — once foundry's `EvmFuzzState` lives behind a
//! pluggable trait, the address path here can grow an optional bias hook.

use crate::{
    Generator, Mutator,
    mutators::{
        havoc as fz,
        seq::{DEFAULT_LIST_MUTATION_WEIGHTS, ListMutation, ListMutator, weighted_pick},
    },
};
use alloy_dyn_abi::{DynSolType, DynSolValue, Word};
use alloy_primitives::{Address, I256, Sign, U256};
use rand::{Rng, RngCore};

/// Default cap on `Array` growth — matches foundry's historical `MAX_ARRAY_LEN`.
pub const DEFAULT_MAX_ARRAY_LEN: usize = 256;

/// Recursive driver that mutates one [`DynSolValue`] in place by dispatching
/// per type. See module docs for the dispatch rules.
#[derive(Debug)]
pub struct RecursiveMutator<G: Generator> {
    /// Used as the "fresh value" source whenever a type has no specialised
    /// mutator (`String`/`Bytes`/`Function`) or the per-type dispatch elects
    /// to splice in a brand-new value.
    pub generator: G,
    /// Upper bound for `Array` growth via the "extend" mutator.
    pub max_array_len: usize,
}

impl<G: Generator> RecursiveMutator<G> {
    /// New mutator with the given fallback generator and the default array cap.
    pub fn new(generator: G) -> Self {
        Self {
            generator,
            max_array_len: DEFAULT_MAX_ARRAY_LEN,
        }
    }
}

impl<G: Generator> Mutator for RecursiveMutator<G> {
    fn mutate(
        &mut self,
        ty: &DynSolType,
        value: DynSolValue,
        rng: &mut dyn RngCore,
    ) -> DynSolValue {
        let mutated = match value {
            DynSolValue::Bool(b) => Some(DynSolValue::Bool(!b)),
            DynSolValue::Uint(val, size) => {
                mutate_uint(val, size, rng).map(|v| DynSolValue::Uint(v, size))
            }
            DynSolValue::Int(val, size) => {
                mutate_int(val, size, rng).map(|v| DynSolValue::Int(v, size))
            }
            DynSolValue::Address(val) => mutate_address(val, rng).map(DynSolValue::Address),
            DynSolValue::FixedBytes(word, size) => {
                mutate_fixed_bytes(word, size, rng).map(|w| DynSolValue::FixedBytes(w, size))
            }
            DynSolValue::Array(mut values) => {
                if let DynSolType::Array(elem_ty) = ty
                    && !values.is_empty()
                {
                    let list = ListMutator::default();
                    let mutation = weighted_pick(DEFAULT_LIST_MUTATION_WEIGHTS, rng).copied();
                    values = match mutation {
                        Some(action @ (ListMutation::Prefix | ListMutation::Suffix)) => list
                            .mutate_with(
                                action,
                                &values,
                                None,
                                rng,
                                |rng| {
                                    Ok::<DynSolValue, std::convert::Infallible>(
                                        self.generator.generate(elem_ty, rng),
                                    )
                                },
                                |_value, _rng| Ok(()),
                            )
                            .expect("array value generation is infallible")
                            .unwrap_or(values),
                        Some(ListMutation::Item) => list
                            .mutate_with(
                                ListMutation::Item,
                                &values,
                                None,
                                rng,
                                |_rng| {
                                    Ok::<DynSolValue, std::convert::Infallible>(DynSolValue::Bool(
                                        false,
                                    ))
                                },
                                |value, rng| {
                                    let old = std::mem::replace(value, DynSolValue::Bool(false));
                                    *value = self.mutate(elem_ty, old, rng);
                                    Ok(())
                                },
                            )
                            .expect("array value mutation is infallible")
                            .unwrap_or(values),
                        Some(mutation) => list
                            .mutate_with(
                                mutation,
                                &values,
                                None,
                                rng,
                                |_rng| {
                                    Ok::<DynSolValue, std::convert::Infallible>(DynSolValue::Bool(
                                        false,
                                    ))
                                },
                                |_value, _rng| Ok(()),
                            )
                            .expect("array structural mutation is infallible")
                            .unwrap_or(values),
                        None => values,
                    };
                    values.truncate(self.max_array_len);
                    Some(DynSolValue::Array(values))
                } else {
                    None
                }
            }
            DynSolValue::FixedArray(mut values) => {
                if let DynSolType::FixedArray(elem_ty, _) = ty
                    && !values.is_empty()
                {
                    self.mutate_random_elem(&mut values, elem_ty, rng);
                    Some(DynSolValue::FixedArray(values))
                } else {
                    None
                }
            }
            DynSolValue::Tuple(mut values) => {
                if let DynSolType::Tuple(types) = ty
                    && !values.is_empty()
                {
                    self.mutate_random_tuple_elem(&mut values, types, rng);
                    Some(DynSolValue::Tuple(values))
                } else {
                    None
                }
            }
            DynSolValue::CustomStruct {
                name,
                prop_names,
                tuple: mut values,
            } => {
                let types = match ty {
                    DynSolType::CustomStruct { tuple, .. } | DynSolType::Tuple(tuple) => {
                        Some(tuple.as_slice())
                    }
                    _ => None,
                };
                if let Some(types) = types
                    && !values.is_empty()
                {
                    self.mutate_random_tuple_elem(&mut values, types, rng);
                    Some(DynSolValue::CustomStruct {
                        name,
                        prop_names,
                        tuple: values,
                    })
                } else {
                    None
                }
            }
            // Bytes/String/Function: just resample.
            _ => None,
        };

        mutated.unwrap_or_else(|| self.generator.generate(ty, rng))
    }
}

impl<G: Generator> RecursiveMutator<G> {
    fn mutate_random_elem(
        &mut self,
        elems: &mut [DynSolValue],
        elem_ty: &DynSolType,
        rng: &mut dyn RngCore,
    ) {
        let i = rng.random_range(0..elems.len());
        // Take the slot out so we can call &mut self recursively without aliasing.
        let old = std::mem::replace(&mut elems[i], DynSolValue::Bool(false));
        elems[i] = self.mutate(elem_ty, old, rng);
    }

    fn mutate_random_tuple_elem(
        &mut self,
        elems: &mut [DynSolValue],
        types: &[DynSolType],
        rng: &mut dyn RngCore,
    ) {
        let i = rng.random_range(0..elems.len());
        let old = std::mem::replace(&mut elems[i], DynSolValue::Bool(false));
        elems[i] = self.mutate(&types[i], old, rng);
    }
}

/// Pick one of `{arith, bit_flip, interesting_byte, interesting_word, interesting_dword}`
/// uniformly and return the mutated `U256`, or `None` if the chosen mutation
/// could not be applied (e.g. interesting_word on `uint8`).
pub fn mutate_uint(val: U256, size: usize, rng: &mut dyn RngCore) -> Option<U256> {
    let mut bytes: [u8; 32] = val.to_be_bytes();
    let suffix = &mut bytes[32 - size / 8..];
    let ok = match rng.random_range(0..=4u32) {
        0 => fz::arith(suffix, rng),
        1 => fz::bit_flip(suffix, rng),
        2 => fz::interesting_byte(suffix, rng),
        3 => fz::interesting_word(suffix, rng),
        4 => fz::interesting_dword(suffix, rng),
        _ => unreachable!(),
    };
    if !ok {
        return None;
    }
    validate_uint_mutation(val, U256::from_be_bytes(bytes), size)
}

/// Signed sibling of [`mutate_uint`].
pub fn mutate_int(val: I256, size: usize, rng: &mut dyn RngCore) -> Option<I256> {
    let mut bytes: [u8; 32] = val.to_be_bytes();
    let suffix = &mut bytes[32 - size / 8..];
    let ok = match rng.random_range(0..=4u32) {
        0 => fz::arith(suffix, rng),
        1 => fz::bit_flip(suffix, rng),
        2 => fz::interesting_byte(suffix, rng),
        3 => fz::interesting_word(suffix, rng),
        4 => fz::interesting_dword(suffix, rng),
        _ => unreachable!(),
    };
    if !ok {
        return None;
    }
    validate_int_mutation(val, I256::from_be_bytes(bytes), size)
}

/// Apply one of the byte-level mutators to the address bytes.
///
/// No dictionary or sender-filter awareness — see module docs.
pub fn mutate_address(val: Address, rng: &mut dyn RngCore) -> Option<Address> {
    let mut mutated = val;
    let ok = match rng.random_range(0..=3u32) {
        0 => fz::bit_flip(mutated.as_mut_slice(), rng),
        1 => fz::interesting_byte(mutated.as_mut_slice(), rng),
        2 => fz::interesting_word(mutated.as_mut_slice(), rng),
        3 => fz::interesting_dword(mutated.as_mut_slice(), rng),
        _ => unreachable!(),
    };
    if !ok || mutated == val {
        return None;
    }
    Some(mutated)
}

/// Mutate the leading `size` bytes of a [`Word`] (i.e. `bytesN`).
pub fn mutate_fixed_bytes(word: Word, size: usize, rng: &mut dyn RngCore) -> Option<Word> {
    let mut bytes = word;
    let slice = &mut bytes[..size];
    let ok = match rng.random_range(0..=3u32) {
        0 => fz::bit_flip(slice, rng),
        1 => fz::interesting_byte(slice, rng),
        2 => fz::interesting_word(slice, rng),
        3 => fz::interesting_dword(slice, rng),
        _ => unreachable!(),
    };
    if !ok || word == bytes {
        return None;
    }
    Some(bytes)
}

fn validate_uint_mutation(original: U256, mutated: U256, size: usize) -> Option<U256> {
    if mutated == original {
        return None;
    }
    let max = if size < 256 {
        (U256::from(1) << size) - U256::from(1)
    } else {
        U256::MAX
    };
    (mutated < max).then_some(mutated)
}

fn validate_int_mutation(original: I256, mutated: I256, size: usize) -> Option<I256> {
    if mutated == original {
        return None;
    }
    let max_abs = (U256::from(1) << (size - 1)) - U256::from(1);
    match mutated.sign() {
        Sign::Positive => mutated < I256::overflowing_from_sign_and_abs(Sign::Positive, max_abs).0,
        Sign::Negative => mutated > I256::overflowing_from_sign_and_abs(Sign::Negative, max_abs).0,
    }
    .then_some(mutated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generators::RandomGenerator;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn make_mutator() -> RecursiveMutator<RandomGenerator> {
        RecursiveMutator::new(RandomGenerator::default())
    }

    #[test]
    fn bool_flips() {
        let mut m = make_mutator();
        let mut rng = StdRng::seed_from_u64(0);
        for _ in 0..10 {
            assert_eq!(
                m.mutate(&DynSolType::Bool, DynSolValue::Bool(true), &mut rng),
                DynSolValue::Bool(false)
            );
        }
    }

    #[test]
    fn uint_changes_value_or_falls_back() {
        let mut m = make_mutator();
        let mut rng = StdRng::seed_from_u64(1);
        let v = DynSolValue::Uint(U256::from(0x1234u64), 64);
        let mut changed = 0;
        for _ in 0..200 {
            let mutated = m.mutate(&DynSolType::Uint(64), v.clone(), &mut rng);
            // Either a real mutation or a fresh fallback.
            if mutated != v {
                changed += 1;
            }
        }
        assert!(changed > 0);
    }

    #[test]
    fn array_mutation_preserves_outer_shape() {
        let mut m = make_mutator();
        let mut rng = StdRng::seed_from_u64(2);
        let ty = DynSolType::Array(Box::new(DynSolType::Uint(64)));
        let v = DynSolValue::Array(vec![
            DynSolValue::Uint(U256::from(1u64), 64),
            DynSolValue::Uint(U256::from(2u64), 64),
        ]);
        for _ in 0..50 {
            match m.mutate(&ty, v.clone(), &mut rng) {
                DynSolValue::Array(_) => {}
                other => panic!("array mutation produced {other:?}"),
            }
        }
    }

    #[test]
    fn tuple_recurses_into_random_element() {
        let mut m = make_mutator();
        let mut rng = StdRng::seed_from_u64(3);
        let ty = DynSolType::Tuple(vec![DynSolType::Bool, DynSolType::Uint(8)]);
        let v = DynSolValue::Tuple(vec![
            DynSolValue::Bool(true),
            DynSolValue::Uint(U256::ZERO, 8),
        ]);
        for _ in 0..50 {
            match m.mutate(&ty, v.clone(), &mut rng) {
                DynSolValue::Tuple(items) => assert_eq!(items.len(), 2),
                other => panic!("tuple mutation produced {other:?}"),
            }
        }
    }
}

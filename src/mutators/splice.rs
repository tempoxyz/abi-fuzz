//! Nautilus-style typed subtree splice mutator.
//!
//! Walks the input value tree, picks a uniformly random node, and replaces it
//! with a same-typed subtree drawn from a [`Dictionary`]. When the dictionary
//! has nothing to suggest at the chosen node (`sample(ty, rng)` returns
//! `None`), the input is returned unchanged.
//!
//! Mirrors LibAFL's `NautilusSpliceMutator`:
//! [grammartec/mutator.rs#L143](https://github.com/AFLplusplus/LibAFL/blob/main/crates/libafl/src/common/nautilus/grammartec/mutator.rs#L143).
//!
//! Unlike [`crate::RecursiveMutator`], this mutator does **not** invent new
//! values out of thin air — it only splices in what the dictionary already
//! knows. Compose the two together (e.g. via [`crate::ScheduledMutator`]) to
//! get both "splice known good" and "perturb existing" behaviours.

use crate::{Dictionary, Mutator};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use rand::{Rng, RngCore};

/// Splice a same-typed subtree from a [`Dictionary`] into a uniformly random
/// node of the input tree. See module docs.
pub struct SpliceMutator<D: Dictionary> {
    /// The dictionary consulted at the chosen splice site.
    pub dict: D,
}

impl<D: Dictionary> SpliceMutator<D> {
    /// Create a new splice mutator backed by the given dictionary.
    pub fn new(dict: D) -> Self {
        Self { dict }
    }
}

impl<D: Dictionary> std::fmt::Debug for SpliceMutator<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpliceMutator").finish()
    }
}

impl<D: Dictionary> Mutator for SpliceMutator<D> {
    fn mutate(
        &mut self,
        ty: &DynSolType,
        value: DynSolValue,
        rng: &mut dyn RngCore,
    ) -> DynSolValue {
        let n = node_count(&value);
        if n == 0 {
            return value;
        }
        let target = rng.random_range(0..n);
        let mut counter = 0usize;
        splice_at(ty, value, target, &mut counter, &self.dict, rng)
    }
}

/// Count the nodes in a [`DynSolValue`] tree (root + every child, recursively).
fn node_count(v: &DynSolValue) -> usize {
    1 + match v {
        DynSolValue::Tuple(vs) | DynSolValue::Array(vs) | DynSolValue::FixedArray(vs) => {
            vs.iter().map(node_count).sum()
        }
        DynSolValue::CustomStruct { tuple, .. } => tuple.iter().map(node_count).sum(),
        _ => 0,
    }
}

/// Pre-order DFS walk: when `*counter == target` and the dictionary yields a
/// matching value, splice it in. Otherwise recurse into children.
fn splice_at<D: Dictionary>(
    ty: &DynSolType,
    value: DynSolValue,
    target: usize,
    counter: &mut usize,
    dict: &D,
    rng: &mut dyn RngCore,
) -> DynSolValue {
    let here = *counter;
    *counter += 1;
    if here == target
        && let Some(repl) = dict.sample(ty, rng)
    {
        return repl;
    }
    match (ty, value) {
        (DynSolType::Tuple(tys), DynSolValue::Tuple(vs)) if tys.len() == vs.len() => {
            DynSolValue::Tuple(
                tys.iter()
                    .zip(vs)
                    .map(|(t, v)| splice_at(t, v, target, counter, dict, rng))
                    .collect(),
            )
        }
        (DynSolType::Array(ety), DynSolValue::Array(vs)) => DynSolValue::Array(
            vs.into_iter()
                .map(|v| splice_at(ety, v, target, counter, dict, rng))
                .collect(),
        ),
        (DynSolType::FixedArray(ety, _), DynSolValue::FixedArray(vs)) => DynSolValue::FixedArray(
            vs.into_iter()
                .map(|v| splice_at(ety, v, target, counter, dict, rng))
                .collect(),
        ),
        (
            DynSolType::CustomStruct {
                tuple: ttys,
                name,
                prop_names,
            },
            DynSolValue::CustomStruct { tuple: vs, .. },
        ) if ttys.len() == vs.len() => DynSolValue::CustomStruct {
            name: name.clone(),
            prop_names: prop_names.clone(),
            tuple: ttys
                .iter()
                .zip(vs)
                .map(|(t, v)| splice_at(t, v, target, counter, dict, rng))
                .collect(),
        },
        (_, value) => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{Address, U256};

    /// A trivial dictionary that always returns a fixed value for `Address`.
    struct FixedAddress(Address);
    impl Dictionary for FixedAddress {
        fn sample(&self, ty: &DynSolType, _rng: &mut dyn RngCore) -> Option<DynSolValue> {
            match ty {
                DynSolType::Address => Some(DynSolValue::Address(self.0)),
                _ => None,
            }
        }
    }

    #[test]
    fn splice_replaces_address_in_nested_tuple() {
        let target_addr = Address::repeat_byte(0xab);
        let dict = FixedAddress(target_addr);
        let mut mutator = SpliceMutator::new(dict);
        let mut rng = rand::rng();

        let ty = DynSolType::Tuple(vec![
            DynSolType::Uint(256),
            DynSolType::Address,
            DynSolType::Array(Box::new(DynSolType::Address)),
        ]);
        let value = DynSolValue::Tuple(vec![
            DynSolValue::Uint(U256::from(7), 256),
            DynSolValue::Address(Address::ZERO),
            DynSolValue::Array(vec![
                DynSolValue::Address(Address::ZERO),
                DynSolValue::Address(Address::ZERO),
            ]),
        ]);

        // Run many rounds and verify at least one splice produces the target address.
        let mut saw_splice = false;
        for _ in 0..200 {
            let mutated = mutator.mutate(&ty, value.clone(), &mut rng);
            if format!("{mutated:?}").contains(&format!("{target_addr:?}")) {
                saw_splice = true;
                break;
            }
        }
        assert!(
            saw_splice,
            "expected splice mutator to substitute the dict address at least once"
        );
    }

    #[test]
    fn splice_no_op_when_dict_returns_none() {
        struct EmptyDict;
        impl Dictionary for EmptyDict {
            fn sample(&self, _ty: &DynSolType, _rng: &mut dyn RngCore) -> Option<DynSolValue> {
                None
            }
        }
        let mut mutator = SpliceMutator::new(EmptyDict);
        let mut rng = rand::rng();
        let ty = DynSolType::Address;
        let value = DynSolValue::Address(Address::repeat_byte(0x42));
        let out = mutator.mutate(&ty, value.clone(), &mut rng);
        assert!(format!("{out:?}") == format!("{value:?}"));
    }
}

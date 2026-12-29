//! Nautilus-style typed subtree splice mutator.
//!
//! Walks the input value tree, picks a uniformly random node, and replaces it
//! with a same-typed subtree drawn from a [`Dictionary`]. When the dictionary
//! has nothing to suggest at the chosen node (`sample(ty, rng)` returns
//! `None`), the value is left untouched and `mutate` returns `false`.
//!
//! Mirrors LibAFL's `NautilusSpliceMutator`:
//! [grammartec/mutator.rs#L143](https://github.com/AFLplusplus/LibAFL/blob/main/crates/libafl/src/common/nautilus/grammartec/mutator.rs#L143).
//!
//! Unlike [`crate::mutators::RecursiveMutator`], this mutator does **not** invent new
//! values out of thin air — it only splices in what the dictionary already
//! knows. Compose the two together (e.g. via [`crate::mutators::ScheduledMutator`]) to
//! get both "splice known good" and "perturb existing" behaviours.

use crate::{Dictionary, Mutator};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use rand::{Rng, RngCore};

/// Splice a same-typed subtree from a [`Dictionary`] into a uniformly random
/// node of the input tree, leaving the value untouched on a dictionary miss.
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
    fn mutate(&mut self, ty: &DynSolType, value: &mut DynSolValue, rng: &mut dyn RngCore) -> bool {
        let target = rng.random_range(0..node_count(value));
        let Some((node_ty, node)) = node_at(ty, value, target) else {
            return false;
        };
        let Some(replacement) = self.dict.sample(node_ty, rng) else {
            return false;
        };
        *node = replacement;
        true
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

/// The node of `value` at pre-order `index`, where `value` itself is 0, with its
/// type. Returns `None` if the walk meets a value whose shape does not match its
/// type.
fn node_at<'a>(
    ty: &'a DynSolType,
    value: &'a mut DynSolValue,
    index: usize,
) -> Option<(&'a DynSolType, &'a mut DynSolValue)> {
    let Some(index) = index.checked_sub(1) else {
        return Some((ty, value));
    };
    match (ty, value) {
        (DynSolType::Array(elem_ty), DynSolValue::Array(values))
        | (DynSolType::FixedArray(elem_ty, _), DynSolValue::FixedArray(values)) => {
            let (i, index) = locate(values, index)?;
            node_at(elem_ty, &mut values[i], index)
        }
        (
            DynSolType::Tuple(types) | DynSolType::CustomStruct { tuple: types, .. },
            DynSolValue::Tuple(values) | DynSolValue::CustomStruct { tuple: values, .. },
        ) => {
            // Checked here because a guard conflicts with returning a borrow of `values`.
            if types.len() != values.len() {
                return None;
            }
            let (i, index) = locate(values, index)?;
            node_at(&types[i], &mut values[i], index)
        }
        _ => None,
    }
}

/// The position in `values` of the child holding their pre-order node `index`,
/// and the node's index within that child.
fn locate(values: &[DynSolValue], mut index: usize) -> Option<(usize, usize)> {
    for (i, value) in values.iter().enumerate() {
        let len = node_count(value);
        if index < len {
            return Some((i, index));
        }
        index -= len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::SpliceMutator;
    use crate::{Mutator, TokenSet};
    use alloy_dyn_abi::{DynSolType, DynSolValue};
    use alloy_primitives::{Address, U256};
    use rand::{SeedableRng, rngs::StdRng};

    #[test]
    fn splice_replaces_the_chosen_node_only_on_a_hit() {
        const KNOWN: Address = Address::repeat_byte(1);
        let mut rng = StdRng::seed_from_u64(0);
        let mut mutator = SpliceMutator::new(TokenSet::from_pairs([(
            DynSolType::Address,
            DynSolValue::Address(KNOWN),
        )]));
        let nested = |address| {
            DynSolValue::Tuple(vec![
                DynSolValue::Bool(true),
                DynSolValue::Array(vec![DynSolValue::Tuple(vec![
                    DynSolValue::Uint(U256::ONE, 8),
                    DynSolValue::Address(address),
                ])]),
            ])
        };
        // Only the address, one of six nodes, has a dictionary entry. A value whose
        // shape does not match its type hides the nodes below it.
        for (ty, value, spliced) in [
            (
                "(bool,(uint8,address)[])",
                nested(Address::ZERO),
                Some(nested(KNOWN)),
            ),
            (
                "(address)",
                DynSolValue::Array(vec![Address::ZERO.into()]),
                None,
            ),
            (
                "(address)",
                DynSolValue::Tuple(vec![Address::ZERO.into(); 2]),
                None,
            ),
        ] {
            let ty: DynSolType = ty.parse().unwrap();
            let mut hits = 0;
            for _ in 0..60 {
                let mut mutated = value.clone();
                let hit = mutator.mutate(&ty, &mut mutated, &mut rng);
                let expected = if hit { spliced.as_ref() } else { Some(&value) };
                assert_eq!(Some(&mutated), expected, "{ty}");
                hits += usize::from(hit);
            }
            assert_eq!(hits > 0, spliced.is_some(), "{ty}: {hits} hits");
        }
    }
}

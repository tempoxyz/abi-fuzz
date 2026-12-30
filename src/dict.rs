//! Pluggable dictionary for biasing generation and mutation toward known
//! "interesting" values.
//!
//! The trait is consulted from two places in the library:
//! 1. [`crate::generators::RandomGenerator`] — at every `generate(ty, rng)` call. With
//!    probability [`crate::generators::RandomGenerator::dict_bias`] the dictionary is
//!    queried first; only on `None` does the generator fall back to its
//!    type-driven random sampling. This is the leaf bias that front-loads
//!    source literals, push-bytes, prior call args, and decoded return values
//!    into the very first generated input. Echidna's default `dictFreq` is
//!    `0.40` (40% dict / 60% random); foundry uses `100` (always-dict,
//!    fall-through on miss) — pick whatever fits your workload.
//! 2. [`crate::mutators::SpliceMutator`] — at every `mutate(ty, value, rng)` call. A
//!    uniformly random node is selected from the input value tree and replaced
//!    with `dict.sample(node_ty, rng)` (Nautilus-style typed subtree splice).
//!
//! Implementations decide what counts as "interesting" — for example, foundry
//! sources its dictionary from EVM state values (storage slots, push bytes,
//! event topics, return values) plus harvested source-AST literals.

use crate::conforms;
use alloy_dyn_abi::{DynSolType, DynSolValue};
use rand::{Rng, RngCore};
use std::collections::HashMap;

/// A typed value oracle for [`DynSolType`].
///
/// Implementors return `Some(value)` when they have a value matching `ty` to
/// suggest, or `None` to defer to random generation / leave a value unchanged.
///
/// The returned [`DynSolValue`] **must** [`conform`](crate::conforms) to
/// `ty` — the generator and mutator do not re-check.
pub trait Dictionary: Send + Sync {
    /// Sample a value matching `ty` from the dictionary. Return `None` to fall
    /// through to random generation / no-op mutation.
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue>;
}

/// A bucketed typed-token dictionary.
///
/// Values are grouped by their [`DynSolType`] and sampled only from the bucket
/// matching the requested type. Buckets are sampled uniformly.
#[derive(Debug, Clone)]
pub struct TokenSet {
    buckets: HashMap<DynSolType, Bucket>,
    capacity: Option<usize>,
    checkpoint: Option<Checkpoint>,
}

impl Default for TokenSet {
    fn default() -> Self {
        Self::new(None)
    }
}

impl TokenSet {
    /// Create an empty token set with an optional per-bucket capacity.
    pub fn new(capacity: Option<usize>) -> Self {
        Self {
            buckets: HashMap::new(),
            capacity,
            checkpoint: None,
        }
    }

    /// Build a token set from `(type, value)` pairs.
    pub fn from_pairs(it: impl IntoIterator<Item = (DynSolType, DynSolValue)>) -> Self {
        let mut set = Self::default();
        set.extend(it);
        set
    }

    /// Set a per-bucket capacity.
    pub const fn with_capacity(mut self, capacity: Option<usize>) -> Self {
        self.capacity = capacity;
        self
    }

    /// Extend this token set from `(type, value)` pairs, skipping values that
    /// do not [`conform`](crate::conforms) to their type.
    pub fn extend(&mut self, it: impl IntoIterator<Item = (DynSolType, DynSolValue)>) -> &mut Self {
        for (ty, value) in it {
            // Skipping nonconforming pairs is this method's documented contract.
            let _ = self.insert(ty, value);
        }
        self
    }

    /// Insert one typed token, honoring the per-bucket capacity.
    ///
    /// Returns `false`, inserting nothing, when `value` does not
    /// [`conform`](crate::conforms) to `ty`.
    ///
    /// When a capped bucket is full, replacement proceeds round-robin through
    /// the bucket. This keeps long campaigns from always preserving the oldest
    /// values or always rejecting the newest values.
    #[must_use]
    pub fn insert(&mut self, ty: DynSolType, value: DynSolValue) -> bool {
        if !conforms(&ty, &value) {
            return false;
        }
        let bucket = self.buckets.entry(ty.clone()).or_default();

        let Some(capacity) = self.capacity else {
            bucket.values.push(value);
            return true;
        };
        if capacity == 0 {
            return true;
        }
        if bucket.values.len() < capacity {
            bucket.values.push(value);
            return true;
        }

        let index = bucket.drop_cursor % bucket.values.len();
        let evicted = std::mem::replace(&mut bucket.values[index], value);
        bucket.drop_cursor = (index + 1) % bucket.values.len();
        // Round-robin reaches every slot within `len` overwrites, so later ones need no undo.
        if let Some(checkpoint) = &mut self.checkpoint
            && let Some((len, _, overwrites)) = checkpoint.buckets.get_mut(&ty)
            && *overwrites < bucket.values.len()
        {
            *overwrites += 1;
            if index < *len {
                checkpoint.undo.push((ty, index, evicted));
            }
        }
        true
    }

    /// Checkpoint the current state, replacing any previous checkpoint.
    pub fn checkpoint(&mut self) {
        self.checkpoint = Some(Checkpoint {
            buckets: self
                .buckets
                .iter()
                .map(|(ty, bucket)| (ty.clone(), (bucket.values.len(), bucket.drop_cursor, 0)))
                .collect(),
            undo: Vec::new(),
        });
    }

    /// Restore and consume the checkpoint; returns `false`, changing nothing, if there is none.
    pub fn restore(&mut self) -> bool {
        let Some(checkpoint) = self.checkpoint.take() else {
            return false;
        };
        for (ty, index, value) in checkpoint.undo {
            if let Some(bucket) = self.buckets.get_mut(&ty) {
                bucket.values[index] = value;
            }
        }
        self.buckets.retain(|ty, bucket| {
            let Some(&(len, drop_cursor, _)) = checkpoint.buckets.get(ty) else {
                return false;
            };
            bucket.values.truncate(len);
            bucket.drop_cursor = drop_cursor;
            true
        });
        true
    }

    /// Returns true if no tokens are present.
    pub fn is_empty(&self) -> bool {
        self.buckets.values().all(|bucket| bucket.values.is_empty())
    }

    /// Number of typed tokens across all buckets.
    pub fn len(&self) -> usize {
        self.buckets
            .values()
            .map(|bucket| bucket.values.len())
            .sum()
    }
}

impl Dictionary for TokenSet {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        let values = &self.buckets.get(ty)?.values;
        if values.is_empty() {
            return None;
        }

        let index = rng.random_range(0..values.len());
        Some(values[index].clone())
    }
}

#[derive(Debug, Clone, Default)]
struct Bucket {
    values: Vec<DynSolValue>,
    drop_cursor: usize,
}

#[derive(Debug, Clone)]
struct Checkpoint {
    /// Per bucket: its length and drop cursor at the checkpoint, and overwrites since.
    buckets: HashMap<DynSolType, (usize, usize, usize)>,
    /// First overwritten value of each slot that existed at the checkpoint.
    undo: Vec<(DynSolType, usize, DynSolValue)>,
}

/// Dictionary layers searched in a random order.
///
/// Each sample tries every layer at most once; the first hit wins.
#[derive(Clone, Copy)]
pub struct LayeredDict<'a>(
    /// Dictionary layers.
    pub &'a [&'a dyn Dictionary],
);

impl Dictionary for LayeredDict<'_> {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        let mut remaining = (0..self.0.len()).collect::<Vec<_>>();
        while !remaining.is_empty() {
            let index = rng.random_range(0..remaining.len());
            let dict = self.0[remaining.swap_remove(index)];
            if let Some(value) = dict.sample(ty, rng) {
                return Some(value);
            }
        }
        None
    }
}

// Forwarding impls so callers can pass shared / borrowed dictionaries when
// they need to. Implementations that own per-worker state can remain naked
// `D: Dictionary` types — no boxing required.
impl<T: Dictionary + ?Sized> Dictionary for std::sync::Arc<T> {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        (**self).sample(ty, rng)
    }
}

impl<T: Dictionary + ?Sized> Dictionary for Box<T> {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        (**self).sample(ty, rng)
    }
}

impl<T: Dictionary + ?Sized> Dictionary for &T {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        (**self).sample(ty, rng)
    }
}

#[cfg(test)]
mod tests {
    use super::TokenSet;
    use alloy_dyn_abi::{DynSolType, DynSolValue};
    use alloy_primitives::Address;
    use test_case::test_case;

    #[test_case(2, &[1, 2], &[3], &[], &[1, 2]; "overwrite after checkpoint")]
    #[test_case(1, &[1], &[2, 3], &[], &[1]; "repeated overwrites of one slot")]
    #[test_case(2, &[1, 2, 3], &[4], &[5], &[3, 5]; "drop cursor")]
    #[test_case(2, &[], &[1], &[], &[]; "new type dropped")]
    fn restore_returns_to_the_checkpoint(
        capacity: usize,
        before: &[u8],
        after: &[u8],
        then: &[u8],
        expected: &[u8],
    ) {
        let address = |byte: &u8| {
            (
                DynSolType::Address,
                DynSolValue::Address(Address::repeat_byte(*byte)),
            )
        };
        let mut tokens = TokenSet::new(Some(capacity));
        tokens.extend(before.iter().map(address));
        tokens.checkpoint();
        tokens.extend(after.iter().map(address));
        assert!(tokens.restore());
        assert!(!tokens.restore());
        tokens.extend(then.iter().map(address));
        let values = tokens
            .buckets
            .get(&DynSolType::Address)
            .map_or(&[][..], |bucket| &bucket.values);
        let expected: Vec<_> = expected.iter().map(|byte| address(byte).1).collect();
        assert_eq!(values, expected);
    }
}

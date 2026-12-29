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

use crate::{conforms, width};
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
pub trait Dictionary {
    /// Sample a value matching `ty` from the dictionary. Return `None` to fall
    /// through to random generation / no-op mutation.
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue>;
}

/// A bucketed typed-token dictionary.
///
/// Values are grouped by their [`DynSolType`] and sampled only from the bucket
/// matching the requested type. Buckets are sampled uniformly.
///
/// Integers are bucketed by sign and width rounded up to 8 bits; `uintN` / `intN` sample every
/// value that fits. Capacity, drop cursors and checkpoints apply per bucket, these included.
#[derive(Debug, Clone)]
pub struct TokenSet {
    /// Uint width classes, then int width classes, then the buckets in `types`.
    buckets: Vec<Bucket>,
    types: HashMap<DynSolType, usize>,
    capacity: Option<usize>,
    /// Overwritten `(bucket, slot, value)`s since the latest checkpoint, if any.
    undo: Option<Vec<(usize, usize, DynSolValue)>>,
    generation: u64,
}

#[derive(Debug, Clone, Default)]
struct Bucket {
    values: Vec<DynSolValue>,
    drop_cursor: usize,
}

/// Width classes per integer sign: 8, 16, ..., 256 bits.
const INT_CLASSES: usize = 32;

impl Default for TokenSet {
    fn default() -> Self {
        Self::new(None)
    }
}

/// Restorable [`TokenSet`] checkpoint.
///
/// Snapshots only store per-bucket lengths and drop cursors. Restoring truncates
/// values appended after the checkpoint and puts back values overwritten since; it
/// intentionally does not clone token contents. Only the most recent checkpoint is restorable.
#[derive(Debug)]
pub struct Snapshot {
    buckets: Vec<(usize, usize)>,
    generation: u64,
}

impl TokenSet {
    /// Create an empty token set with an optional per-bucket capacity.
    pub fn new(capacity: Option<usize>) -> Self {
        Self {
            buckets: vec![Bucket::default(); 2 * INT_CLASSES],
            types: HashMap::new(),
            capacity,
            undo: None,
            generation: 0,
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
        let index = match &value {
            DynSolValue::Uint(word, _) => word.bit_len().saturating_sub(1) / 8,
            DynSolValue::Int(word, _) => INT_CLASSES + (width::int_width(*word) - 1) / 8,
            _ => match self.types.get(&ty) {
                Some(&index) => index,
                None => {
                    self.buckets.push(Bucket::default());
                    self.types.insert(ty, self.buckets.len() - 1);
                    self.buckets.len() - 1
                }
            },
        };
        let bucket = &mut self.buckets[index];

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

        let slot = bucket.drop_cursor % bucket.values.len();
        let prev_value = std::mem::replace(&mut bucket.values[slot], value);
        bucket.drop_cursor = (slot + 1) % bucket.values.len();
        if let Some(undo) = &mut self.undo {
            undo.push((index, slot, prev_value));
        }
        true
    }

    /// Create a checkpoint, invalidating earlier ones; until the next `restore`,
    /// memory grows with each capped-bucket overwrite.
    pub fn checkpoint(&mut self) -> Snapshot {
        self.generation += 1;
        self.undo = Some(Vec::new());
        Snapshot {
            buckets: self
                .buckets
                .iter()
                .map(|bucket| (bucket.values.len(), bucket.drop_cursor))
                .collect(),
            generation: self.generation,
        }
    }

    /// Restore the token set to exactly its state at the most recent checkpoint.
    pub fn restore(&mut self, snapshot: Snapshot) {
        debug_assert_eq!(snapshot.generation, self.generation, "stale snapshot");
        for (index, slot, value) in self.undo.take().into_iter().flatten().rev() {
            self.buckets[index].values[slot] = value;
        }
        self.buckets.truncate(snapshot.buckets.len());
        self.types
            .retain(|_, index| *index < snapshot.buckets.len());
        for (bucket, (len, drop_cursor)) in self.buckets.iter_mut().zip(snapshot.buckets) {
            bucket.values.truncate(len);
            bucket.drop_cursor = drop_cursor;
        }
    }

    /// Returns true if no tokens are present.
    pub fn is_empty(&self) -> bool {
        self.buckets.iter().all(|bucket| bucket.values.is_empty())
    }

    /// Number of typed tokens across all buckets.
    pub fn len(&self) -> usize {
        self.buckets.iter().map(|bucket| bucket.values.len()).sum()
    }
}

impl Dictionary for TokenSet {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        let (classes, bits) = match *ty {
            DynSolType::Uint(bits) => (&self.buckets[..INT_CLASSES], bits),
            DynSolType::Int(bits) => (&self.buckets[INT_CLASSES..2 * INT_CLASSES], bits),
            _ => {
                let bucket = &self.buckets[*self.types.get(ty)?].values;
                if bucket.is_empty() {
                    return None;
                }
                let index = rng.random_range(0..bucket.len());
                return Some(bucket[index].clone());
            }
        };
        let classes = &classes[..(bits / 8).min(INT_CLASSES)];
        let total = classes.iter().map(|bucket| bucket.values.len()).sum();
        if total == 0 {
            return None;
        }
        let mut index = rng.random_range(0..total);
        for bucket in classes {
            if let Some(value) = bucket.values.get(index) {
                let mut value = value.clone();
                if let DynSolValue::Uint(_, size) | DynSolValue::Int(_, size) = &mut value {
                    *size = bits;
                }
                return Some(value);
            }
            index -= bucket.values.len();
        }
        None
    }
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
    use super::{Dictionary, TokenSet};
    use alloy_dyn_abi::{DynSolType, DynSolValue};
    use alloy_primitives::{Address, I256, U256};
    use rand::{SeedableRng, rngs::StdRng};
    use test_case::test_case;

    #[test_case(
        DynSolValue::Uint(U256::from(u64::MAX), 256),
        DynSolValue::Uint(U256::from(u64::MAX) + U256::ONE, 256),
        DynSolValue::Uint(U256::from(u64::MAX), 64);
        "uint"
    )]
    #[test_case(
        DynSolValue::Int(I256::try_from(i64::MIN).unwrap(), 256),
        DynSolValue::Int(I256::try_from(i64::MIN).unwrap() - I256::ONE, 256),
        DynSolValue::Int(I256::try_from(i64::MIN).unwrap(), 64);
        "int"
    )]
    fn integers_are_sampled_for_every_width_they_fit(
        fits: DynSolValue,
        wide: DynSolValue,
        expected: DynSolValue,
    ) {
        let tokens =
            TokenSet::from_pairs([fits, wide].map(|value| (value.as_type().unwrap(), value)));
        let ty = expected.as_type().unwrap();
        let mut rng = StdRng::seed_from_u64(0);
        for _ in 0..64 {
            assert_eq!(tokens.sample(&ty, &mut rng), Some(expected.clone()));
        }
    }

    #[test]
    fn restore_undoes_overwrites_of_full_buckets() {
        let [a, b, c] = [1, 2, 3].map(|byte| DynSolValue::Address(Address::repeat_byte(byte)));
        let mut tokens = TokenSet::new(Some(2));
        tokens.extend([a.clone(), b.clone()].map(|value| (DynSolType::Address, value)));
        let snapshot = tokens.checkpoint();
        assert!(tokens.insert(DynSolType::Address, c));
        tokens.restore(snapshot);
        assert_eq!(
            tokens.buckets[tokens.types[&DynSolType::Address]].values,
            [a, b]
        );
    }
}

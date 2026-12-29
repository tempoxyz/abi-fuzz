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

/// Width classes per integer sign: 8, 16, ..., 256 bits.
const INT_CLASSES: usize = 32;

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
/// Integers are instead bucketed by sign and width class (bits rounded up to 8), each capped alone.
/// `uintN` / `intN` (N in 8, 16, ..=256) sample a uniform fitting class, then a value in it.
#[derive(Debug, Clone)]
pub struct TokenSet {
    /// Uint width classes, then int width classes, then the buckets in `types`.
    buckets: Vec<Bucket>,
    /// Bucket index of each non-integer type.
    types: HashMap<DynSolType, usize>,
    /// Values kept per bucket; `None` is unbounded.
    capacity: Option<usize>,
    /// State that `restore` returns to.
    checkpoint: Option<Checkpoint>,
}

impl Default for TokenSet {
    fn default() -> Self {
        Self::new(None)
    }
}

impl TokenSet {
    /// Create an empty token set with an optional per-bucket (for integers, per-class) capacity.
    pub fn new(capacity: Option<usize>) -> Self {
        Self {
            buckets: std::iter::repeat_with(Bucket::default)
                .take(2 * INT_CLASSES)
                .collect(),
            types: HashMap::new(),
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

    /// Set a per-bucket (for integers, per-class) capacity.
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
            _ => *self.types.entry(ty).or_insert_with(|| {
                self.buckets.push(Bucket::default());
                self.buckets.len() - 1
            }),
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
        // Round-robin reaches every slot within `len` overwrites, so later ones need no undo.
        if let Some(checkpoint) = &mut self.checkpoint
            && let Some((len, _, overwrites)) = checkpoint.buckets.get_mut(index)
            && *overwrites < bucket.values.len()
        {
            *overwrites += 1;
            if slot < *len {
                checkpoint.undo.push((index, slot, prev_value));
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
                .map(|bucket| (bucket.values.len(), bucket.drop_cursor, 0))
                .collect(),
            undo: Vec::new(),
        });
    }

    /// Restore and consume the checkpoint; returns `false`, changing nothing, if there is none.
    pub fn restore(&mut self) -> bool {
        let Some(checkpoint) = self.checkpoint.take() else {
            return false;
        };
        for (index, slot, value) in checkpoint.undo {
            self.buckets[index].values[slot] = value;
        }
        self.buckets.truncate(checkpoint.buckets.len());
        self.types
            .retain(|_, index| *index < checkpoint.buckets.len());
        for (bucket, (len, drop_cursor, _)) in self.buckets.iter_mut().zip(checkpoint.buckets) {
            bucket.values.truncate(len);
            bucket.drop_cursor = drop_cursor;
        }
        true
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
                let values = &self.buckets[*self.types.get(ty)?].values;
                if values.is_empty() {
                    return None;
                }
                return Some(values[rng.random_range(0..values.len())].clone());
            }
        };
        let classes = &classes[..(bits / 8).min(INT_CLASSES)];
        let filled = || {
            classes
                .iter()
                .map(|bucket| &bucket.values)
                .filter(|values| !values.is_empty())
        };
        let count = filled().count();
        if count == 0 {
            return None;
        }
        let values = filled().nth(rng.random_range(0..count))?;
        let mut value = values[rng.random_range(0..values.len())].clone();
        if let DynSolValue::Uint(_, size) | DynSolValue::Int(_, size) = &mut value {
            *size = bits;
        }
        Some(value)
    }
}

#[derive(Debug, Clone, Default)]
struct Bucket {
    values: Vec<DynSolValue>,
    drop_cursor: usize,
}

#[derive(Debug, Clone)]
struct Checkpoint {
    /// Per bucket: length and drop cursor at the checkpoint, and overwrites since.
    buckets: Vec<(usize, usize, usize)>,
    /// First overwritten `(bucket, slot, value)` of each slot that existed at the checkpoint.
    undo: Vec<(usize, usize, DynSolValue)>,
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
    fn integer_sampling_is_uniform_over_classes() {
        let mut tokens = TokenSet::default();
        tokens.extend((0..1000u64).map(|value| {
            (
                DynSolType::Uint(8),
                DynSolValue::Uint(U256::from(value % 256), 8),
            )
        }));
        assert!(tokens.insert(DynSolType::Uint(256), DynSolValue::Uint(U256::MAX, 256)));
        let mut rng = StdRng::seed_from_u64(0);
        let wide = (0..1000)
            .filter(|_| {
                tokens.sample(&DynSolType::Uint(256), &mut rng)
                    == Some(DynSolValue::Uint(U256::MAX, 256))
            })
            .count();
        assert!((400..600).contains(&wide), "{wide}");
    }

    #[test_case(2, &[1, 2], &[3], &[], &[1, 2]; "overwrite after checkpoint")]
    #[test_case(1, &[1], &[2, 3], &[], &[1]; "repeated overwrites of one slot")]
    #[test_case(2, &[1, 2], &[3; 100], &[], &[1, 2]; "many overwrites")]
    #[test_case(2, &[1, 2, 3], &[4], &[5], &[3, 5]; "drop cursor")]
    #[test_case(2, &[], &[1], &[], &[]; "new type dropped")]
    #[test_case(2, &[], &[1], &[2], &[2]; "new type reinserted")]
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
        let expected: Vec<_> = expected.iter().map(|byte| address(byte).1).collect();
        let mut rng = StdRng::seed_from_u64(0);
        let samples: Vec<_> = (0..64)
            .filter_map(|_| tokens.sample(&DynSolType::Address, &mut rng))
            .collect();
        assert_eq!(tokens.len(), expected.len());
        assert!(samples.iter().all(|value| expected.contains(value)));
        assert!(expected.iter().all(|value| samples.contains(value)));
    }
}

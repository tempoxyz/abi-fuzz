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
    buckets: HashMap<DynSolType, Vec<DynSolValue>>,
    capacity: Option<usize>,
    drop_cursor: HashMap<DynSolType, usize>,
}

impl Default for TokenSet {
    fn default() -> Self {
        Self::new(None)
    }
}

/// Restorable [`TokenSet`] checkpoint.
///
/// Snapshots only store per-bucket lengths and drop cursors. Restoring truncates
/// values appended after the checkpoint; it intentionally does not clone token
/// contents.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    lengths: HashMap<DynSolType, usize>,
    drop_cursor: HashMap<DynSolType, usize>,
}

impl TokenSet {
    /// Create an empty token set with an optional per-bucket capacity.
    pub fn new(capacity: Option<usize>) -> Self {
        Self {
            buckets: HashMap::new(),
            capacity,
            drop_cursor: HashMap::new(),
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
            bucket.push(value);
            return true;
        };
        if capacity == 0 {
            return true;
        }
        if bucket.len() < capacity {
            bucket.push(value);
            return true;
        }

        let cursor = self.drop_cursor.entry(ty).or_default();
        let index = *cursor % bucket.len();
        bucket[index] = value;
        *cursor = (index + 1) % bucket.len();
        true
    }

    /// Create a checkpoint that can be restored by truncating buckets.
    pub fn checkpoint(&self) -> Snapshot {
        Snapshot {
            lengths: self
                .buckets
                .iter()
                .map(|(ty, values)| (ty.clone(), values.len()))
                .collect(),
            drop_cursor: self.drop_cursor.clone(),
        }
    }

    /// Restore a previous checkpoint by truncating buckets to recorded lengths.
    pub fn restore(&mut self, snapshot: Snapshot) {
        self.buckets.retain(|ty, values| {
            let Some(len) = snapshot.lengths.get(ty).copied() else {
                return false;
            };
            values.truncate(len);
            true
        });
        self.drop_cursor = snapshot.drop_cursor;
    }

    /// Returns true if no tokens are present.
    pub fn is_empty(&self) -> bool {
        self.buckets.values().all(Vec::is_empty)
    }

    /// Number of typed tokens across all buckets.
    pub fn len(&self) -> usize {
        self.buckets.values().map(Vec::len).sum()
    }
}

impl Dictionary for TokenSet {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        let bucket = self.buckets.get(ty)?;
        if bucket.is_empty() {
            return None;
        }

        let index = rng.random_range(0..bucket.len());
        Some(bucket[index].clone())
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

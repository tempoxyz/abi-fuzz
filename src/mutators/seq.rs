//! List-level mutations on caller-owned vectors.
//!
//! Mirrors the AFL-style "queue mutation" shapes — splice, repeat, interleave,
//! prefix-replace, suffix-replace — generic over any `T: Clone`. ABI-agnostic:
//! the same primitives work for `Vec<u8>` corpora, transaction sequences,
//! token streams, etc.
//!
//! Use [`SeqContext`] and [`SeqMutator`] for prefix-aware generation.
//! Use [`ListEdit`] to track original positions across in-place mutations.

use rand::{
    Rng, RngCore,
    distr::{Distribution, Uniform},
};
use std::{num::NonZeroUsize, ops::Range};

mod context;
pub use context::{Corpus, DonorPool, Local, SeqContext, SeqMutator};

/// List-level mutation choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListMutation {
    /// Splice random sub-ranges of this list and a donor list.
    Splice,
    /// Repeat a single item by inserting `N` copies at a random position.
    Repeat,
    /// Interleave two sequences element-by-element.
    Interleave,
    /// Replace a prefix of `1..=len` items with freshly generated items.
    Prefix,
    /// Replace a suffix of `1..=len` items with freshly generated items.
    Suffix,
    /// Mutate one item.
    Item,
    /// Swap two distinct positions in a sequence.
    Swap,
    /// Delete a random position from a sequence.
    Delete,
}

/// A structural edit with positions in the original list.
///
/// Apply one edit to the list it was sampled from. Use [`Self::origin`] to
/// look up saved results for [`IdRemap`](super::IdRemap) during replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListEdit {
    /// Remove one item.
    Delete(usize),
    /// Insert extra copies immediately before the original.
    Repeat {
        /// Position to copy.
        index: usize,
        /// Number of extra copies.
        count: NonZeroUsize,
    },
    /// Exchange two items.
    Swap(usize, usize),
}

impl ListEdit {
    /// Sample a deletion, or return `None` for fewer than two items.
    pub fn delete(len: usize, rng: &mut dyn RngCore) -> Option<Self> {
        (len > 1).then(|| Self::Delete(rng.random_range(0..len)))
    }

    /// Sample two distinct positions, or return `None` for fewer than two items.
    pub fn swap(len: usize, rng: &mut dyn RngCore) -> Option<Self> {
        if len < 2 {
            return None;
        }
        let i = rng.random_range(0..len);
        let j = rng.random_range(0..len - 1);
        Some(Self::Swap(i, j + usize::from(j >= i)))
    }

    /// Sample extra copies. Returns `None` for an empty list, empty range or zero copies.
    pub fn repeat(len: usize, count: Range<usize>, rng: &mut dyn RngCore) -> Option<Self> {
        if len == 0 || count.is_empty() {
            return None;
        }
        let count = NonZeroUsize::new(rng.random_range(count))?;
        Some(Self::Repeat {
            index: rng.random_range(0..len),
            count,
        })
    }

    /// First position that may change. Resume here if the harness has a
    /// snapshot of the state immediately before this position.
    pub fn start(self) -> usize {
        match self {
            Self::Delete(i) | Self::Repeat { index: i, .. } => i,
            Self::Swap(i, j) => i.min(j),
        }
    }

    /// Original position of an item at `index` in the edited list.
    /// All copies of a repeated item share the same original position.
    pub fn origin(self, index: usize) -> usize {
        match self {
            Self::Delete(i) if index >= i => index + 1,
            Self::Repeat { index: i, count } if index > i => index - count.get().min(index - i),
            Self::Swap(i, j) if index == i => j,
            Self::Swap(i, j) if index == j => i,
            _ => index,
        }
    }

    /// Apply in place. All positions must be valid in `items`.
    pub fn apply<T: Clone>(self, items: &mut Vec<T>) {
        match self {
            Self::Delete(i) => {
                items.remove(i);
            }
            Self::Swap(i, j) => items.swap(i, j),
            Self::Repeat {
                index,
                count: NonZeroUsize::MIN,
            } => items.insert(index, items[index].clone()),
            Self::Repeat { index, count } => {
                items.splice(
                    index..index,
                    std::iter::repeat_n(items[index].clone(), count.get()),
                );
            }
        }
    }
}

/// The sampled operation. Structural edits retain original positions for replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeqEdit {
    /// Combined two random ranges.
    Splice,
    /// Mixed two sequences element by element.
    Interleave,
    /// Original slots replaced by fresh batches. Never empty.
    Replace(Range<usize>),
    /// Mutated this position.
    Item(usize),
    /// A swap, deletion or repetition with a mapping to original positions.
    Structural(ListEdit),
}

/// Default weighted mutation policy for list mutation.
pub const DEFAULT_LIST_MUTATION_WEIGHTS: &[(ListMutation, u32)] = &[
    (ListMutation::Splice, 100),
    (ListMutation::Repeat, 500),
    (ListMutation::Interleave, 100),
    (ListMutation::Prefix, 300),
    (ListMutation::Suffix, 500),
    (ListMutation::Item, 300),
    (ListMutation::Swap, 500),
    (ListMutation::Delete, 500),
];

/// Configured list mutator. [`SeqMutator::mutate_sequence`] uses the input
/// as its own donor. Use [`Corpus`] to borrow a second sequence.
/// Both return the applied [`SeqEdit`], or `None` if no edit applies, such as zero
/// copies or an interleave without a donor.
#[derive(Debug, Clone)]
pub struct ListMutator<'a> {
    /// Weighted actions to choose from.
    pub weights: &'a [(ListMutation, u32)],
    /// Number of extra copies inserted by [`ListMutation::Repeat`].
    pub repeat_count: Range<usize>,
}

impl Default for ListMutator<'static> {
    fn default() -> Self {
        Self::new(DEFAULT_LIST_MUTATION_WEIGHTS)
    }
}

impl<'a> ListMutator<'a> {
    /// Create a list mutator with caller-supplied weights.
    pub fn new(weights: &'a [(ListMutation, u32)]) -> Self {
        Self {
            weights,
            repeat_count: 1..32,
        }
    }

    /// Override the number of extra copies inserted by [`ListMutation::Repeat`].
    pub fn with_repeat_count(mut self, repeat_count: Range<usize>) -> Self {
        self.repeat_count = repeat_count;
        self
    }

    fn sample(&self, op: ListMutation, len: usize, rng: &mut dyn RngCore) -> Option<SeqEdit> {
        if len == 0 {
            return None;
        }
        Some(match op {
            ListMutation::Splice => SeqEdit::Splice,
            ListMutation::Interleave => SeqEdit::Interleave,
            ListMutation::Prefix => SeqEdit::Replace(0..rng.random_range(1..=len)),
            ListMutation::Suffix => SeqEdit::Replace(rng.random_range(0..len)..len),
            ListMutation::Item => SeqEdit::Item(rng.random_range(0..len)),
            ListMutation::Swap => SeqEdit::Structural(ListEdit::swap(len, rng)?),
            ListMutation::Delete => SeqEdit::Structural(ListEdit::delete(len, rng)?),
            ListMutation::Repeat => {
                SeqEdit::Structural(ListEdit::repeat(len, self.repeat_count.clone(), rng)?)
            }
        })
    }
}

/// Draw a nonempty range inside `0..len`. `len` must be nonzero.
fn random_range(len: usize, rng: &mut dyn RngCore) -> Range<usize> {
    let start = rng.random_range(0..len);
    let end = rng.random_range(start + 1..=len);
    start..end
}

/// Pick one item by weight. Returns `None` if `weighted` is empty or the
/// weights sum to zero or overflow `u32`.
pub fn weighted_pick<'a, T>(weighted: &'a [(T, u32)], rng: &mut dyn RngCore) -> Option<&'a T> {
    let total = weighted
        .iter()
        .try_fold(0u32, |sum, (_, w)| sum.checked_add(*w))?;
    // Use the same draw as WeightedIndex without allocating cumulative weights.
    let mut draw = Uniform::new(0, total).ok()?.sample(rng);
    for (item, weight) in weighted {
        if draw < *weight {
            return Some(item);
        }
        draw -= weight;
    }
    None
}

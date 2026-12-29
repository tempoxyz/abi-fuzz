//! List-level mutations on slices and caller-owned vectors.
//!
//! Mirrors the AFL-style "queue mutation" shapes — splice, repeat, interleave,
//! prefix-replace, suffix-replace — generic over any `T: Clone`. ABI-agnostic:
//! the same primitives work for `Vec<u8>` corpora, transaction sequences,
//! token streams, etc.
//!
//! Use [`SeqContext`] and [`SeqMutator`] for prefix-aware generation.
//! Use [`ListEdit`] to track original positions across in-place mutations.
//! Guard empty inputs before calling [`splice`], [`repeat`], or [`suffix_replace`].

use rand::{
    Rng, RngCore,
    distr::{Distribution, Uniform},
};
use std::{
    num::NonZeroUsize,
    ops::{Range, RangeInclusive},
};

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
        random_distinct_pair(0..len, rng).map(|(i, j)| Self::Swap(i, j))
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

    // Build the final layout directly when the source is borrowed.
    fn applied<T: Clone>(self, items: &[T]) -> Vec<T> {
        match self {
            Self::Delete(i) => [&items[..i], &items[i + 1..]].concat(),
            Self::Swap(i, j) => {
                let mut out = items.to_vec();
                out.swap(i, j);
                out
            }
            Self::Repeat { index, count } => {
                let (head, tail) = items.split_at(index);
                head.iter()
                    .chain(std::iter::repeat_n(&tail[0], count.get()))
                    .chain(tail)
                    .cloned()
                    .collect()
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

/// Result of mutating a list.
#[derive(Debug, Clone)]
pub struct ListMutationResult<T> {
    /// The mutation that was selected.
    pub mutation: ListMutation,
    /// The generated list.
    pub list: Vec<T>,
}

/// Configured list mutator. [`SeqMutator::mutate_sequence`] uses the input
/// as its own donor. Use [`Corpus`] to borrow a second sequence.
/// Mutations return `None` if no edit applies or the edit reproduces the input by position.
/// Equal-valued items can still yield an identical list.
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

    /// Generate a fresh list.
    pub fn generate<T, E>(
        &self,
        len: RangeInclusive<usize>,
        rng: &mut dyn RngCore,
        mut fresh: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
    ) -> Result<Vec<T>, E> {
        let len = rng.random_range(len);
        (0..len).map(|_| fresh(rng)).collect()
    }

    /// Mutate a list by selecting one configured action.
    ///
    /// `donor` is used by splice/interleave; when it is absent or empty, splice
    /// uses `list` and interleave skips. `fresh` is used by prefix/suffix
    /// replacement. `mutate_item` is used by [`ListMutation::Item`].
    pub fn mutate<T: Clone, E>(
        &self,
        list: &[T],
        donor: Option<&[T]>,
        rng: &mut dyn RngCore,
        fresh: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
        mutate_item: impl FnMut(&mut T, &mut dyn RngCore) -> Result<(), E>,
    ) -> Result<Option<ListMutationResult<T>>, E> {
        let Some(&mutation) = weighted_pick(self.weights, rng) else {
            return Ok(None);
        };
        Ok(self
            .mutate_with(mutation, list, donor, rng, fresh, mutate_item)?
            .map(|list| ListMutationResult { mutation, list }))
    }

    /// Mutate a list with one specific action.
    pub fn mutate_with<T: Clone, E>(
        &self,
        mutation: ListMutation,
        list: &[T],
        donor: Option<&[T]>,
        rng: &mut dyn RngCore,
        fresh: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
        mut mutate_item: impl FnMut(&mut T, &mut dyn RngCore) -> Result<(), E>,
    ) -> Result<Option<Vec<T>>, E> {
        let Some(edit) = self.sample(mutation, list.len(), rng) else {
            return Ok(None);
        };
        let donor = donor.filter(|d| !d.is_empty());
        Ok(Some(match edit {
            SeqEdit::Splice => {
                let Some((head, tail)) = splice_ranges(list.len(), donor.map(<[_]>::len), rng)
                else {
                    return Ok(None);
                };
                [&list[head], &donor.unwrap_or(list)[tail]].concat()
            }
            SeqEdit::Interleave => {
                let mut out = list.to_vec();
                if !donor.is_some_and(|donor| interleave_into(&mut out, donor, rng)) {
                    return Ok(None);
                }
                out
            }
            SeqEdit::Replace(range) => replace(list, range, rng, fresh)?,
            SeqEdit::Item(i) => {
                let mut out = list.to_vec();
                mutate_item(&mut out[i], rng)?;
                out
            }
            SeqEdit::Structural(edit) => edit.applied(list),
        }))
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

/// Splice random ranges of `a` and `b` together: `a[s1..e1] || b[s2..e2]`.
///
/// Both inputs must be nonempty. Each sampled range may be empty and can reach
/// the last item of its input.
pub fn splice<T: Clone>(a: &[T], b: &[T], rng: &mut dyn RngCore) -> Vec<T> {
    let a = &a[random_range(a.len(), rng)];
    let b = &b[random_range(b.len(), rng)];
    [a, b].concat()
}

/// Replace a random sub-range of `seq` with N copies of a single random
/// element of `seq`. Output length is unchanged.
pub fn repeat<T: Clone>(seq: &[T], rng: &mut dyn RngCore) -> Vec<T> {
    let mut out = seq.to_vec();
    let r = random_range(seq.len(), rng);
    let item_idx = rng.random_range(0..seq.len());
    let count = r.end - r.start;
    let repeated = vec![seq[item_idx].clone(); count];
    out.splice(r, repeated);
    out
}

/// Interleave two sequences element-by-element, picking from each with 50/50
/// odds. Output length is `min(a.len(), b.len())`.
pub fn interleave<T: Clone>(a: &[T], b: &[T], rng: &mut dyn RngCore) -> Vec<T> {
    let mut out = a[..a.len().min(b.len())].to_vec();
    interleave_into(&mut out, b, rng);
    out
}

/// Replace a random-length prefix of `seq` using `factory(rng)` for each new
/// element. Prefix length ∈ `[0, seq.len()]`. Errors propagate from `factory`.
pub fn prefix_replace<T: Clone, E>(
    seq: &[T],
    rng: &mut dyn RngCore,
    factory: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
) -> Result<Vec<T>, E> {
    replace(seq, 0..rng.random_range(0..=seq.len()), rng, factory)
}

/// Replace a random-length suffix of `seq` using `factory(rng)` for each new
/// element. Suffix length ∈ `[0, seq.len())`. Errors propagate from `factory`.
pub fn suffix_replace<T: Clone, E>(
    seq: &[T],
    rng: &mut dyn RngCore,
    factory: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
) -> Result<Vec<T>, E> {
    let start = seq.len() - rng.random_range(0..seq.len());
    replace(seq, start..seq.len(), rng, factory)
}

fn replace<T: Clone, E>(
    seq: &[T],
    range: Range<usize>,
    rng: &mut dyn RngCore,
    mut factory: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
) -> Result<Vec<T>, E> {
    let mut out = Vec::with_capacity(seq.len());
    out.extend_from_slice(&seq[..range.start]);
    for _ in 0..range.len() {
        out.push(factory(rng)?);
    }
    out.extend_from_slice(&seq[range.end..]);
    Ok(out)
}

/// Draw a start, then an exclusive end from `start..=len`.
fn random_range(len: usize, rng: &mut dyn RngCore) -> Range<usize> {
    let start = rng.random_range(0..len);
    let end = rng.random_range(start..=len);
    start..end
}

/// Splice ranges of a nonempty list and its donor, or `None` if a self-splice
/// (`donor_len` is `None`) would reproduce the list.
fn splice_ranges(
    len: usize,
    donor_len: Option<usize>,
    rng: &mut dyn RngCore,
) -> Option<(Range<usize>, Range<usize>)> {
    let head = random_range(len, rng);
    let tail = random_range(donor_len.unwrap_or(len), rng);
    let reproduces = donor_len.is_none()
        && head.len() + tail.len() == len
        && (head.is_empty() || head.start == 0)
        && (tail.is_empty() || tail.start == head.len());
    (!reproduces).then_some((head, tail))
}

/// Keep each item or take the donor's at its position, truncating to the donor's
/// length. Returns whether `items` changed by position.
fn interleave_into<T: Clone>(items: &mut Vec<T>, donor: &[T], rng: &mut dyn RngCore) -> bool {
    let mut changed = donor.len() < items.len();
    items.truncate(donor.len());
    for (item, other) in items.iter_mut().zip(donor) {
        if !rng.random::<bool>() {
            item.clone_from(other);
            changed = true;
        }
    }
    changed
}

/// Swap two distinct random positions inside `range`. Returns the input as-is
/// when `range.len() < 2` (no distinct pair exists).
pub fn swap_distinct<T: Clone>(seq: &[T], range: Range<usize>, rng: &mut dyn RngCore) -> Vec<T> {
    match random_distinct_pair(range, rng) {
        Some((i, j)) => ListEdit::Swap(i, j).applied(seq),
        None => seq.to_vec(),
    }
}

/// Remove one random element in `range`. Caller must ensure `seq.len() > 1`
/// (we always leave at least one element behind).
pub fn delete_at<T: Clone>(seq: &[T], range: Range<usize>, rng: &mut dyn RngCore) -> Vec<T> {
    debug_assert!(seq.len() > 1, "delete_at requires seq.len() > 1");
    if range.is_empty() {
        return seq.to_vec();
    }
    ListEdit::Delete(rng.random_range(range)).applied(seq)
}

/// Pick one element inside `range` and insert `count` copies of it at that
/// position. Output length is `seq.len() + count`.
pub fn repeat_insert<T: Clone>(
    seq: &[T],
    range: Range<usize>,
    count: usize,
    rng: &mut dyn RngCore,
) -> Vec<T> {
    let Some(count) = NonZeroUsize::new(count).filter(|_| !range.is_empty()) else {
        return seq.to_vec();
    };
    ListEdit::Repeat {
        index: rng.random_range(range),
        count,
    }
    .applied(seq)
}

/// Pick two distinct uniform indices inside `range`. Returns `None` when
/// `range.len() < 2`.
pub fn random_distinct_pair(range: Range<usize>, rng: &mut dyn RngCore) -> Option<(usize, usize)> {
    if range.len() < 2 {
        return None;
    }
    let idx1 = rng.random_range(range.clone());
    let mut idx2 = rng.random_range(range.start..range.end - 1);
    if idx2 >= idx1 {
        idx2 += 1;
    }
    Some((idx1, idx2))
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

/// Pick a sub-range of `seq` of length `>= min_len` positioned according to
/// `position`:
///
/// * `Position::Any` — full slice (`0..seq.len()`).
/// * `Position::Prefix` — `0..k` for some `k ∈ [min_len, seq.len()]`.
/// * `Position::Suffix` — `(seq.len() - k)..seq.len()` for the same `k`.
///
/// Returns `None` when `seq.len() < min_len`.
pub fn positioned_range(
    seq_len: usize,
    position: Position,
    min_len: usize,
    rng: &mut dyn RngCore,
) -> Option<Range<usize>> {
    if seq_len < min_len {
        return None;
    }
    match position {
        Position::Any => Some(0..seq_len),
        Position::Prefix => Some(0..rng.random_range(min_len..=seq_len)),
        Position::Suffix => {
            let len = rng.random_range(min_len..=seq_len);
            Some((seq_len - len)..seq_len)
        }
    }
}

/// Where in a sequence a positional mutator should operate.
///
/// Used by [`positioned_range`] to bias structural mutators (`swap`, `delete`,
/// `repeat_insert`) toward the head, tail, or anywhere in a sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    /// Anywhere in the sequence.
    Any,
    /// Restrict to a prefix.
    Prefix,
    /// Restrict to a suffix.
    Suffix,
}

/// Interleave the first `first_len` items of `first` with the first
/// `second_len` items of `second`, alternating one-by-one. When one side runs
/// out, the remainder of the other side is appended in order.
///
/// Output length is `first_len + second_len`.
pub fn interleave_prefixes<T: Clone>(
    first: &[T],
    first_len: usize,
    second: &[T],
    second_len: usize,
) -> Vec<T> {
    let mut out = Vec::with_capacity(first_len + second_len);
    let mut first_iter = first.iter().take(first_len);
    let mut second_iter = second.iter().take(second_len);
    loop {
        match (first_iter.next(), second_iter.next()) {
            (Some(a), Some(b)) => {
                out.push(a.clone());
                out.push(b.clone());
            }
            (Some(a), None) => {
                out.push(a.clone());
                out.extend(first_iter.cloned());
                break;
            }
            (None, Some(b)) => {
                out.push(b.clone());
                out.extend(second_iter.cloned());
                break;
            }
            (None, None) => break,
        }
    }
    out
}

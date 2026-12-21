//! List-level mutations on `&[T]`.
//!
//! Mirrors the AFL-style "queue mutation" shapes — splice, repeat, interleave,
//! prefix-replace, suffix-replace — generic over any `T: Clone`. ABI-agnostic:
//! the same primitives work for `Vec<u8>` corpora, transaction sequences,
//! token streams, etc.
//!
//! Use [`ListEdit`] to track original positions across in-place mutations.
//! Guard empty inputs before calling [`splice`], [`repeat`], or [`suffix_replace`].

use rand::{
    Rng, RngCore,
    distr::{Distribution, weighted::WeightedIndex},
};
use std::{
    num::NonZeroUsize,
    ops::{Range, RangeInclusive},
};

/// List-level mutation choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListMutation {
    /// Splice random sub-ranges of this list and a donor list.
    Splice,
    /// Repeat a single item by inserting `N` copies at a random position.
    Repeat,
    /// Interleave two sequences element-by-element.
    Interleave,
    /// Replace a prefix with freshly generated items.
    Prefix,
    /// Replace a suffix with freshly generated items.
    Suffix,
    /// Mutate one item in a cloned sequence.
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

/// Configured list mutator.
#[derive(Debug, Clone)]
pub struct ListMutator<'a> {
    /// Weighted actions to choose from.
    pub weights: &'a [(ListMutation, u32)],
    /// Number of extra copies inserted by [`ListMutation::Repeat`].
    pub repeat_count: Range<usize>,
}

impl Default for ListMutator<'static> {
    fn default() -> Self {
        Self {
            weights: DEFAULT_LIST_MUTATION_WEIGHTS,
            repeat_count: 1..32,
        }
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
    /// `donor` is used by splice/interleave; when it is absent or empty those
    /// mutations use `list` as their donor. `fresh` is used by prefix/suffix
    /// replacement. `mutate_item` is used by [`ListMutation::Item`].
    pub fn mutate<T: Clone, E>(
        &self,
        list: &[T],
        donor: Option<&[T]>,
        rng: &mut dyn RngCore,
        mut fresh: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
        mut mutate_item: impl FnMut(&mut T, &mut dyn RngCore) -> Result<(), E>,
    ) -> Result<Option<ListMutationResult<T>>, E> {
        let Some(mutation) = weighted_pick(self.weights, rng).copied() else {
            return Ok(None);
        };
        let Some(list) =
            self.mutate_with(mutation, list, donor, rng, &mut fresh, &mut mutate_item)?
        else {
            return Ok(None);
        };
        Ok(Some(ListMutationResult { mutation, list }))
    }

    /// Mutate a list with one specific action.
    pub fn mutate_with<T: Clone, E>(
        &self,
        mutation: ListMutation,
        list: &[T],
        donor: Option<&[T]>,
        rng: &mut dyn RngCore,
        mut fresh: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
        mut mutate_item: impl FnMut(&mut T, &mut dyn RngCore) -> Result<(), E>,
    ) -> Result<Option<Vec<T>>, E> {
        if list.is_empty() {
            return Ok(None);
        }
        let donor = donor.filter(|donor| !donor.is_empty()).unwrap_or(list);

        let list = match mutation {
            ListMutation::Splice => splice(list, donor, rng),
            ListMutation::Interleave => interleave(list, donor, rng),
            ListMutation::Prefix => prefix_replace(list, rng, &mut fresh)?,
            ListMutation::Suffix => suffix_replace(list, rng, &mut fresh)?,
            ListMutation::Item => {
                let mut out = list.to_vec();
                let idx = rng.random_range(0..out.len());
                mutate_item(&mut out[idx], rng)?;
                out
            }
            ListMutation::Swap | ListMutation::Delete if list.len() < 2 => return Ok(None),
            ListMutation::Swap => swap_distinct(list, 0..list.len(), rng),
            ListMutation::Delete => delete_at(list, 0..list.len(), rng),
            ListMutation::Repeat => {
                if self.repeat_count.is_empty() {
                    return Ok(None);
                }
                let count = rng.random_range(self.repeat_count.clone());
                repeat_insert(list, 0..list.len(), count, rng)
            }
        };

        Ok(Some(list))
    }
}

/// Splice random ranges of `a` and `b` together: `a[s1..e1] || b[s2..e2]`.
///
/// Each range is chosen uniformly at random within its source slice. Result
/// length ∈ `[0, a.len() + b.len()]`.
pub fn splice<T: Clone>(a: &[T], b: &[T], rng: &mut dyn RngCore) -> Vec<T> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    out.extend_from_slice(&a[random_range(a.len(), rng)]);
    out.extend_from_slice(&b[random_range(b.len(), rng)]);
    out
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
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| {
            if rng.random::<bool>() {
                x.clone()
            } else {
                y.clone()
            }
        })
        .collect()
}

/// Replace a random-length prefix of `seq` using `factory(rng)` for each new
/// element. Prefix length ∈ `[0, seq.len()]`. Errors propagate from `factory`.
pub fn prefix_replace<T: Clone, E>(
    seq: &[T],
    rng: &mut dyn RngCore,
    mut factory: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
) -> Result<Vec<T>, E> {
    let mut out = seq.to_vec();
    let n = rng.random_range(0..=seq.len());
    for slot in out.iter_mut().take(n) {
        *slot = factory(rng)?;
    }
    Ok(out)
}

/// Replace a random-length suffix of `seq` using `factory(rng)` for each new
/// element. Suffix length ∈ `[0, seq.len())`. Errors propagate from `factory`.
pub fn suffix_replace<T: Clone, E>(
    seq: &[T],
    rng: &mut dyn RngCore,
    mut factory: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
) -> Result<Vec<T>, E> {
    let mut out = seq.to_vec();
    let n = rng.random_range(0..seq.len());
    let start = seq.len() - n;
    for slot in out.iter_mut().skip(start) {
        *slot = factory(rng)?;
    }
    Ok(out)
}

/// Pick a uniform random sub-range `[start, end)` of `[0, len)` with
/// `start <= end`, both endpoints uniform.
fn random_range(len: usize, rng: &mut dyn RngCore) -> std::ops::Range<usize> {
    let start = rng.random_range(0..len);
    let end = rng.random_range(start..len);
    start..end
}

/// Swap two distinct random positions inside `range`. Returns the input as-is
/// when `range.len() < 2` (no distinct pair exists).
pub fn swap_distinct<T: Clone>(seq: &[T], range: Range<usize>, rng: &mut dyn RngCore) -> Vec<T> {
    let mut out = seq.to_vec();
    if let Some((i, j)) = random_distinct_pair(range, rng) {
        out.swap(i, j);
    }
    out
}

/// Remove one random element in `range`. Caller must ensure `seq.len() > 1`
/// (we always leave at least one element behind).
pub fn delete_at<T: Clone>(seq: &[T], range: Range<usize>, rng: &mut dyn RngCore) -> Vec<T> {
    debug_assert!(seq.len() > 1, "delete_at requires seq.len() > 1");
    let mut out = seq.to_vec();
    if range.is_empty() {
        return out;
    }
    let idx = rng.random_range(range);
    out.remove(idx);
    out
}

/// Pick one element inside `range` and insert `count` copies of it at that
/// position. Output length is `seq.len() + count`.
pub fn repeat_insert<T: Clone>(
    seq: &[T],
    range: Range<usize>,
    count: usize,
    rng: &mut dyn RngCore,
) -> Vec<T> {
    let mut out = seq.to_vec();
    let Some(count) = NonZeroUsize::new(count).filter(|_| !range.is_empty()) else {
        return out;
    };
    ListEdit::Repeat {
        index: rng.random_range(range),
        count,
    }
    .apply(&mut out);
    out
}

/// Pick two distinct uniform indices inside `range`. Returns `None` when
/// `range.len() < 2`.
pub fn random_distinct_pair(range: Range<usize>, rng: &mut dyn RngCore) -> Option<(usize, usize)> {
    if range.len() < 2 {
        return None;
    }
    let start = range.start;
    let end = range.end;
    let idx1 = rng.random_range(range.clone());
    let mut idx2 = rng.random_range(start..end - 1);
    if idx2 >= idx1 {
        idx2 += 1;
    }
    Some((idx1, idx2))
}

/// Pick one item by weight. Returns `None` if `weighted` is empty or the
/// weights are invalid (e.g. all zero, negative). Items are not consumed.
///
/// Useful for selecting a mutator strategy from a fixed table of
/// `(item, weight)` entries — for example a corpus mutation policy where
/// some structural mutators (swap/delete) should fire more often than others
/// (splice/interleave).
pub fn weighted_pick<'a, T>(weighted: &'a [(T, u32)], rng: &mut dyn RngCore) -> Option<&'a T> {
    if weighted.is_empty() {
        return None;
    }
    let dist = WeightedIndex::new(weighted.iter().map(|(_, w)| *w)).ok()?;
    Some(&weighted[dist.sample(rng)].0)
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

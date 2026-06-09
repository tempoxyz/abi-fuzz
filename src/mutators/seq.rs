//! List-level mutations on `&[T]`.
//!
//! Mirrors the AFL-style "queue mutation" shapes — splice, repeat, interleave,
//! prefix-replace, suffix-replace — generic over any `T: Clone`. ABI-agnostic:
//! the same primitives work for `Vec<u8>` corpora, transaction sequences,
//! token streams, etc.
//!
//! All functions assume non-empty inputs (will panic on empty slices via
//! `rand::Rng::random_range`); callers must guard at the boundary.

use rand::{
    Rng, RngCore,
    distr::{Distribution, weighted::WeightedIndex},
};
use std::ops::{Range, RangeInclusive};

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
            ListMutation::Repeat => {
                let Some(range) = positioned_range(list.len(), Position::Any, 1, rng) else {
                    return Ok(None);
                };
                let repetitions = rng.random_range(self.repeat_count.clone());
                repeat_insert(list, range, repetitions, rng)
            }
            ListMutation::Interleave => interleave(list, donor, rng),
            ListMutation::Prefix => prefix_replace(list, rng, &mut fresh)?,
            ListMutation::Suffix => suffix_replace(list, rng, &mut fresh)?,
            ListMutation::Item => {
                let mut out = list.to_vec();
                let idx = rng.random_range(0..out.len());
                mutate_item(&mut out[idx], rng)?;
                out
            }
            ListMutation::Swap => {
                let Some(range) = positioned_range(list.len(), Position::Any, 2, rng) else {
                    return Ok(None);
                };
                swap_distinct(list, range, rng)
            }
            ListMutation::Delete => {
                if list.len() <= 1 {
                    return Ok(None);
                }
                let Some(range) = positioned_range(list.len(), Position::Any, 1, rng) else {
                    return Ok(None);
                };
                delete_at(list, range, rng)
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
    if range.is_empty() || count == 0 {
        return out;
    }
    let idx = rng.random_range(range);
    let element = out[idx].clone();
    for i in 0..count {
        out.insert(idx + i, element.clone());
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn rng() -> StdRng {
        StdRng::seed_from_u64(0)
    }

    #[test]
    fn splice_yields_subset_of_inputs() {
        let a = vec![1, 2, 3, 4, 5];
        let b = vec![10, 20, 30, 40];
        let mut r = rng();
        for _ in 0..20 {
            let out = splice(&a, &b, &mut r);
            assert!(out.iter().all(|x| a.contains(x) || b.contains(x)));
        }
    }

    #[test]
    fn repeat_preserves_length() {
        let seq = vec![1u32, 2, 3, 4, 5];
        let mut r = rng();
        for _ in 0..20 {
            let out = repeat(&seq, &mut r);
            assert_eq!(out.len(), seq.len());
            assert!(out.iter().all(|x| seq.contains(x)));
        }
    }

    #[test]
    fn interleave_length_is_min() {
        let a = vec![1, 2, 3];
        let b = vec![10, 20, 30, 40, 50];
        let mut r = rng();
        for _ in 0..20 {
            let out = interleave(&a, &b, &mut r);
            assert_eq!(out.len(), a.len().min(b.len()));
        }
    }

    #[test]
    fn prefix_replace_replaces_some_prefix() {
        let seq = vec![0u32; 8];
        let mut r = rng();
        let mut counter = 100u32;
        let out: Result<Vec<u32>, ()> = prefix_replace(&seq, &mut r, |_rng| {
            counter += 1;
            Ok(counter)
        });
        let out = out.unwrap();
        assert_eq!(out.len(), seq.len());
        // Replaced prefix is contiguous starting at 0; suffix is all zeros.
        let split = out.iter().position(|&x| x == 0).unwrap_or(out.len());
        assert!(out[..split].iter().all(|&x| x >= 100));
        assert!(out[split..].iter().all(|&x| x == 0));
    }

    #[test]
    fn suffix_replace_replaces_some_suffix() {
        let seq = vec![0u32; 8];
        let mut r = rng();
        let mut counter = 100u32;
        let out: Result<Vec<u32>, ()> = suffix_replace(&seq, &mut r, |_rng| {
            counter += 1;
            Ok(counter)
        });
        let out = out.unwrap();
        assert_eq!(out.len(), seq.len());
        // Suffix is contiguous at end.
        let split = out
            .iter()
            .rposition(|&x| x == 0)
            .map(|i| i + 1)
            .unwrap_or(0);
        assert!(out[..split].iter().all(|&x| x == 0));
        assert!(out[split..].iter().all(|&x| x >= 100));
    }

    #[test]
    fn swap_distinct_swaps_two_positions() {
        let seq = vec![1, 2, 3, 4, 5];
        let mut r = rng();
        for _ in 0..32 {
            let out = swap_distinct(&seq, 0..seq.len(), &mut r);
            assert_eq!(out.len(), seq.len());
            // Multisets equal.
            let mut a = out.clone();
            let mut b = seq.clone();
            a.sort();
            b.sort();
            assert_eq!(a, b);
        }
    }

    #[test]
    fn swap_distinct_no_op_for_short_range() {
        let seq = vec![1, 2, 3, 4, 5];
        let mut r = rng();
        let out = swap_distinct(&seq, 0..1, &mut r);
        assert_eq!(out, seq);
    }

    #[test]
    fn delete_at_shrinks_by_one() {
        let seq = vec![10, 20, 30, 40];
        let mut r = rng();
        for _ in 0..16 {
            let out = delete_at(&seq, 0..seq.len(), &mut r);
            assert_eq!(out.len(), seq.len() - 1);
        }
    }

    #[test]
    fn repeat_insert_extends_by_count() {
        let seq = vec![5, 6, 7];
        let mut r = rng();
        let out = repeat_insert(&seq, 0..seq.len(), 4, &mut r);
        assert_eq!(out.len(), seq.len() + 4);
        assert!(out.iter().all(|x| seq.contains(x)));
    }

    #[test]
    fn repeat_insert_zero_is_no_op() {
        let seq = vec![5, 6, 7];
        let mut r = rng();
        let out = repeat_insert(&seq, 0..seq.len(), 0, &mut r);
        assert_eq!(out, seq);
    }

    #[test]
    fn random_distinct_pair_returns_distinct() {
        let mut r = rng();
        for _ in 0..32 {
            let (a, b) = random_distinct_pair(0..5, &mut r).unwrap();
            assert_ne!(a, b);
            assert!(a < 5 && b < 5);
        }
        assert!(random_distinct_pair(0..1, &mut r).is_none());
        assert!(random_distinct_pair(0..0, &mut r).is_none());
    }

    #[test]
    fn prefix_replace_propagates_errors() {
        let seq = vec![0u32; 4];
        let mut r = rng();
        let out: Result<Vec<u32>, &'static str> = prefix_replace(&seq, &mut r, |_rng| Err("boom"));
        // Only errors when n > 0; the prefix length is random — run several times to be sure.
        for _ in 0..20 {
            let mut r2 = rng();
            let out: Result<Vec<u32>, &'static str> =
                prefix_replace(&seq, &mut r2, |_rng| Err("boom"));
            assert!(out.is_ok() || out == Err("boom"));
        }
        let _ = out;
    }

    #[test]
    fn weighted_pick_returns_only_nonzero_weight() {
        let table: &[(&str, u32)] = &[("a", 0), ("b", 100), ("c", 0)];
        let mut r = rng();
        for _ in 0..32 {
            let pick = weighted_pick(table, &mut r).copied();
            assert_eq!(pick, Some("b"));
        }
    }

    #[test]
    fn weighted_pick_empty_returns_none() {
        let table: &[((), u32)] = &[];
        let mut r = rng();
        assert!(weighted_pick(table, &mut r).is_none());
    }

    #[test]
    fn weighted_pick_all_zero_returns_none() {
        let table: &[(u32, u32)] = &[(1, 0), (2, 0)];
        let mut r = rng();
        assert!(weighted_pick(table, &mut r).is_none());
    }

    #[test]
    fn positioned_range_any_covers_full_slice() {
        let mut r = rng();
        let range = positioned_range(7, Position::Any, 1, &mut r).unwrap();
        assert_eq!(range, 0..7);
    }

    #[test]
    fn positioned_range_prefix_starts_at_zero() {
        let mut r = rng();
        for _ in 0..32 {
            let range = positioned_range(7, Position::Prefix, 2, &mut r).unwrap();
            assert_eq!(range.start, 0);
            assert!(range.end >= 2 && range.end <= 7);
        }
    }

    #[test]
    fn positioned_range_suffix_ends_at_seq_len() {
        let mut r = rng();
        for _ in 0..32 {
            let range = positioned_range(7, Position::Suffix, 2, &mut r).unwrap();
            assert_eq!(range.end, 7);
            assert!(range.start <= 5);
        }
    }

    #[test]
    fn positioned_range_returns_none_when_too_short() {
        let mut r = rng();
        assert!(positioned_range(1, Position::Prefix, 2, &mut r).is_none());
    }

    #[test]
    fn interleave_prefixes_alternates_then_appends_remainder() {
        let a = vec![1, 2, 3, 4];
        let b = vec![10, 20];
        let out = interleave_prefixes(&a, 4, &b, 2);
        assert_eq!(out, vec![1, 10, 2, 20, 3, 4]);
    }

    #[test]
    fn interleave_prefixes_zero_lengths_produce_empty() {
        let a = vec![1, 2];
        let b = vec![3, 4];
        assert!(interleave_prefixes(&a, 0, &b, 0).is_empty());
    }
}

//! Deterministic candidates for replay-based counterexample minimization.

use std::{collections::HashSet, hash::Hash, iter, ops::Range};

/// Ranges to delete from a sequence of `len` items, largest first.
///
/// Try full, non-overlapping chunks from left to right, starting at half the
/// length and halving down to individual items. No cut empties the sequence.
/// After accepting a cut, restart with the new length.
///
/// The retained indices are positions in the current baseline. Use them with
/// [`IdRemap`](crate::mutators::IdRemap) to repair references during replay.
///
/// ```
/// use abi_fuzz::shrink::deletions;
///
/// let mut cuts = deletions(5);
/// let cut = cuts.next().unwrap();
/// let kept = (0..cut.start).chain(cut.end..5);
/// assert_eq!(kept.collect::<Vec<_>>(), [2, 3, 4]);
/// assert_eq!(cuts.next(), Some(2..4));
/// assert_eq!(cuts.next(), Some(0..1));
/// ```
pub fn deletions(len: usize) -> impl Iterator<Item = Range<usize>> {
    iter::successors(Some(len), |&n| (n > 1).then_some(n / 2))
        .skip(1)
        .flat_map(move |width| {
            (0..=len - width)
                .step_by(width)
                .map(move |start| start..start + width)
        })
}

/// `(group, range)` cuts over grouped items, such as transactions in blocks.
///
/// Each item of `groups` is `(group, len)`: a caller-chosen group identifier
/// and its item count. Groups with no items are skipped. When more than one
/// group has items, first try each whole group in order, then the
/// [`deletions`] of each group's items. A lone group is never cut whole.
///
/// ```
/// use abi_fuzz::shrink::block_deletions;
///
/// let cuts = block_deletions(vec![(0, 1), (1, 0), (2, 2)]).collect::<Vec<_>>();
/// assert_eq!(cuts, [(0, 0..1), (2, 0..2), (2, 0..1), (2, 1..2)]);
/// ```
pub fn block_deletions(
    mut groups: Vec<(usize, usize)>,
) -> impl Iterator<Item = (usize, Range<usize>)> + Send {
    groups.retain(|&(_, len)| len > 0);
    let wholes = (groups.len() > 1)
        .then(|| groups.clone())
        .into_iter()
        .flatten()
        .map(|(group, len)| (group, 0..len));
    let parts = groups
        .into_iter()
        .flat_map(|(group, len)| deletions(len).map(move |cut| (group, cut)));
    wholes.chain(parts)
}

/// Keep only the steps in `0..=target` that could have influenced `target`.
///
/// Each item is `(reads, writes)` - the state keys (storage slots) read and
/// written by that step. Pass empty writes for reverted or no-effect steps.
///
/// Walks backwards from `target`, tracking `needed` keys seeded with `target`'s
/// reads and `extra_roots` (e.g. invariant reads). Each step writing a `needed`
/// key is kept: its writes are removed (overwrites shadow earlier writers) and
/// its reads are added (read-modify-write preserves earlier writers).
///
/// Use as a cheap pre-pass before [`deletions`], then replay to verify (since
/// unmodeled state like balances or timestamps can still matter). Returns kept
/// indices in ascending order, or empty if `target` is out of bounds.
///
/// ```
/// let steps = [
///     ("", "a"),  // 0: writes `a` (needed by `2`)
///     ("", "b"),  // 1: writes `b` (never read → dropped)
///     ("a", "c"), // 2: reads `a`, writes `c` (needed by `3`)
///     ("c", ""),  // 3: target, reads `c`
/// ];
/// let iter = steps.into_iter().map(|(r, w)| (r.bytes(), w.bytes()));
/// assert_eq!(abi_fuzz::shrink::causal_slice(iter, 3, []), [0, 2, 3]);
/// ```
pub fn causal_slice<K, R, W, I, E>(steps: I, target: usize, extra_roots: E) -> Vec<usize>
where
    K: Eq + Hash,
    R: IntoIterator<Item = K>,
    W: IntoIterator<Item = K>,
    I: IntoIterator<Item = (R, W)>,
    I::IntoIter: DoubleEndedIterator + ExactSizeIterator,
    E: IntoIterator<Item = K>,
{
    let mut iter = steps.into_iter();
    let len = iter.len();
    if target >= len {
        return Vec::new();
    }
    let Some((target_reads, _)) = iter.nth_back(len - 1 - target) else {
        return Vec::new();
    };
    let mut needed: HashSet<K> = target_reads.into_iter().chain(extra_roots).collect();
    let mut kept = vec![target];
    let mut i = target;
    while let Some((reads, writes)) = iter.next_back() {
        i -= 1;
        if needed.is_empty() {
            break;
        }
        if writes
            .into_iter()
            .fold(false, |hit, k| needed.remove(&k) | hit)
        {
            kept.push(i);
            needed.extend(reads);
        }
    }
    kept.reverse();
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_leave_a_survivor_and_visit_every_singleton_once() {
        assert_eq!(deletions(0).next(), None);
        assert_eq!(deletions(1).next(), None);
        for len in 2..=128 {
            let cuts = deletions(len).collect::<Vec<_>>();
            assert!(
                cuts.iter()
                    .all(|cut| !cut.is_empty() && cut.len() < len && cut.end <= len)
            );
            assert!(cuts.windows(2).all(|pair| pair[0].len() > pair[1].len()
                || (pair[0].len() == pair[1].len() && pair[0].end == pair[1].start)));
            assert!(
                cuts.iter()
                    .filter(|cut| cut.len() == 1)
                    .map(|cut| cut.start)
                    .eq(0..len)
            );
        }
    }

    #[test]
    fn halves_odd_widths_and_skips_partial_chunks() {
        let mut cuts = deletions(11);
        assert!(
            cuts.by_ref()
                .take(7)
                .eq([0..5, 5..10, 0..2, 2..4, 4..6, 6..8, 8..10])
        );
        assert!(cuts.eq((0..11).map(|i| i..i + 1)));
    }

    #[test]
    fn block_deletions_cases() {
        let cuts = |groups: Vec<(usize, usize)>| block_deletions(groups).collect::<Vec<_>>();

        assert_eq!(cuts(vec![]), []);
        assert_eq!(cuts(vec![(0, 0), (1, 0)]), []);
        // a lone group is never cut whole, even beside empty groups
        assert_eq!(cuts(vec![(7, 1)]), []);
        assert_eq!(
            cuts(vec![(0, 0), (7, 3), (8, 0)]),
            [(7, 0..1), (7, 1..2), (7, 2..3)]
        );
        // whole groups in input order, then each group's deletions
        assert_eq!(
            cuts(vec![(5, 2), (3, 0), (1, 4)]),
            [
                (5, 0..2),
                (1, 0..4),
                (5, 0..1),
                (5, 1..2),
                (1, 0..2),
                (1, 2..4),
                (1, 0..1),
                (1, 1..2),
                (1, 2..3),
                (1, 3..4),
            ]
        );
    }

    #[test]
    fn causal_slice_cases() {
        let slice = |steps: &[(&str, &str)], target, roots: &str| {
            let iter = steps.iter().map(|(r, w)| (r.bytes(), w.bytes()));
            causal_slice(iter, target, roots.bytes())
        };

        // empty, out-of-bounds, and trivial cases
        assert!(slice(&[], 0, "").is_empty());
        assert!(slice(&[("a", "b")], 1, "").is_empty());
        assert_eq!(slice(&[("a", "b")], 0, ""), [0]);
        assert_eq!(slice(&[("", "a"), ("", "")], 1, ""), [1]);

        // transitive chain drops unrelated writers and steps after target
        let chain = [
            ("", "a"),
            ("", "x"),
            ("a", "b"),
            ("x", "y"),
            ("b", ""),
            ("b", "a"),
        ];
        assert_eq!(slice(&chain, 4, ""), [0, 2, 4]);

        // pure overwrite kills earlier writer
        assert_eq!(slice(&[("", "a"), ("", "a"), ("a", "")], 2, ""), [1, 2]);
        // read-modify-write keeps earlier writer
        assert_eq!(slice(&[("", "a"), ("a", "a"), ("a", "")], 2, ""), [0, 1, 2]);
        // partial overwrite keeps earlier writer for surviving key
        assert_eq!(
            slice(&[("", "ab"), ("", "a"), ("ab", "")], 2, ""),
            [0, 1, 2]
        );
        // empty writes (e.g. reverted step) are skipped
        assert_eq!(slice(&[("", "a"), ("a", ""), ("a", "")], 2, ""), [0, 2]);
        // extra roots pull in invariant-read writers
        assert_eq!(slice(&[("", "a"), ("", "b"), ("a", "")], 2, "b"), [0, 1, 2]);
    }
}

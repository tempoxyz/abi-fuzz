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

/// 1-pass backward def-use causal slice ending at `target`.
///
/// Seeds the needed key set with the read keys of `target` plus `extra_roots`
/// (such as keys read by an invariant check), then walks backwards through
/// `0..target`. Each step whose write keys intersect the needed set is kept:
/// its written keys are removed (pure overwrites kill earlier writers) and its
/// read keys are inserted (read-modify-write preserves earlier writers).
///
/// Callers should pass empty write sets for reverted or no-effect steps.
/// Returns kept step indices in ascending order, always including `target` when
/// `target` is in bounds and empty otherwise.
///
/// ```
/// use abi_fuzz::shrink::causal_slice;
///
/// let steps: &[(&[u8], &[u8])] = &[
///     (&[], &[1]),
///     (&[], &[2]),
///     (&[1], &[3]),
///     (&[3], &[]),
/// ];
/// assert_eq!(causal_slice(steps.iter().copied(), 3, []), [0, 2, 3]);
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
    fn causal_slice_cases() {
        type Step<'a> = (&'a [u8], &'a [u8]);
        type Case<'a> = (&'a str, &'a [Step<'a>], usize, &'a [u8], &'a [usize]);
        let cases: &[Case<'_>] = &[
            ("empty", &[], 0, &[], &[]),
            ("out_of_bounds", &[(&[1], &[2])], 1, &[], &[]),
            ("single_step", &[(&[1], &[2])], 0, &[], &[0]),
            ("target_no_reads", &[(&[], &[1]), (&[], &[])], 1, &[], &[1]),
            (
                "transitive_drops_unrelated",
                &[
                    (&[], &[1]),
                    (&[], &[9]),
                    (&[1], &[2]),
                    (&[9], &[8]),
                    (&[2], &[]),
                    (&[2], &[1]),
                ],
                4,
                &[],
                &[0, 2, 4],
            ),
            (
                "pure_overwrite_kills_earlier_writer",
                &[(&[], &[1]), (&[], &[1]), (&[1], &[])],
                2,
                &[],
                &[1, 2],
            ),
            (
                "read_modify_write_keeps_earlier_writer",
                &[(&[], &[1]), (&[1], &[1]), (&[1], &[])],
                2,
                &[],
                &[0, 1, 2],
            ),
            (
                "partial_overwrite_keeps_earlier_for_other_key",
                &[(&[], &[1, 2]), (&[], &[1]), (&[1, 2], &[])],
                2,
                &[],
                &[0, 1, 2],
            ),
            (
                "empty_writes_skipped",
                &[(&[], &[1]), (&[1], &[]), (&[1], &[])],
                2,
                &[],
                &[0, 2],
            ),
            (
                "extra_roots_pulls_in_invariant_writer",
                &[(&[], &[1]), (&[], &[2]), (&[1], &[])],
                2,
                &[2],
                &[0, 1, 2],
            ),
        ];

        for &(name, steps, target, roots, expected) in cases {
            let actual = causal_slice(steps.iter().copied(), target, roots);
            assert_eq!(actual, expected, "case {name}");
        }
    }
}

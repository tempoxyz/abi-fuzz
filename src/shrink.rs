//! Deterministic candidates for replay-based counterexample minimization.

use std::{iter, ops::Range};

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
}

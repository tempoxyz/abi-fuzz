use super::{ListMutator, SeqEdit, weighted_pick};
use rand::{Rng, RngCore};
use std::ops::Range;

/// Lends a second sequence to a mutation strategy.
pub trait DonorPool<T> {
    /// Lookup failure.
    type Error;

    /// A missing or empty donor makes the default strategy splice the input with itself and
    /// skip interleaving.
    fn pick(&mut self, rng: &mut dyn RngCore) -> Result<Option<&[T]>, Self::Error>;
}

/// One worker's generation and mutation state. Prefixes include all earlier
/// replacements in this edit. Host state and RNG draws are never rolled back.
pub trait SeqContext {
    /// One sequence element.
    type Item;
    /// Generation or mutation failure.
    type Error;
    /// One generated group, e.g. `[T; 1]` or a prerequisite and its consumer.
    type Batch: IntoIterator<Item = Self::Item, IntoIter: ExactSizeIterator>;

    /// Borrow the worker's RNG for one decision.
    fn rng(&mut self) -> impl RngCore + '_;

    /// Generate a complete group after `prefix`. An empty group skips the edit.
    /// Built-in strategies leave the input unchanged on generation failure.
    fn fresh(&mut self, prefix: &[Self::Item]) -> Result<Self::Batch, Self::Error>;

    /// Edit in place. Leave the item unchanged when returning `false` or an error.
    fn mutate_item(
        &mut self,
        prefix: &[Self::Item],
        item: &mut Self::Item,
    ) -> Result<bool, Self::Error>;

    /// Maximum items per group, unlimited by default. Larger groups skip the
    /// whole edit. Bound allocations inside [`Self::fresh`] before returning.
    fn max_batch_len(&self) -> usize {
        usize::MAX
    }
}

/// A strategy over a caller-owned sequence.
pub trait SeqMutator<C: SeqContext> {
    /// Strategy-specific result, such as a replayable edit or a success flag.
    type Output;

    /// Apply one mutation using the worker's state.
    fn mutate_sequence(
        &mut self,
        input: &mut Vec<C::Item>,
        ctx: &mut C,
    ) -> Result<Self::Output, C::Error>;
}

/// Host-selected edit. Needs neither a donor nor cloneable items.
/// Returns `false` for an invalid index or a skipped edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Local {
    /// Generate after the last item.
    Append,
    /// Replace the item at this index with a fresh batch.
    Replace(usize),
    /// Mutate the item at this index in place.
    Item(usize),
}

impl<C: SeqContext> SeqMutator<C> for Local {
    type Output = bool;

    fn mutate_sequence(&mut self, input: &mut Vec<C::Item>, ctx: &mut C) -> Result<bool, C::Error> {
        let index = match *self {
            Self::Append => input.len(),
            Self::Replace(i) if i < input.len() => i,
            Self::Item(i) if i < input.len() => {
                let (prefix, rest) = input.split_at_mut(i);
                return ctx.mutate_item(prefix, &mut rest[0]);
            }
            _ => return Ok(false),
        };
        let batch = ctx.fresh(&input[..index])?.into_iter();
        if !(1..=ctx.max_batch_len()).contains(&batch.len()) {
            return Ok(false);
        }
        if index == input.len() {
            input.extend(batch);
        } else {
            input.splice(index..=index, batch);
        }
        Ok(true)
    }
}

/// Weighted list mutation with lazy donor selection.
pub struct Corpus<'a, P> {
    /// Operation weights and repeat range.
    pub list: ListMutator<'a>,
    /// Queried only for splice and interleave on nonempty input.
    pub donors: &'a mut P,
}

impl<C: SeqContext<Item: Clone>, P> SeqMutator<C> for Corpus<'_, P>
where
    P: DonorPool<C::Item, Error = C::Error>,
{
    type Output = Option<SeqEdit>;

    fn mutate_sequence(
        &mut self,
        input: &mut Vec<C::Item>,
        ctx: &mut C,
    ) -> Result<Self::Output, C::Error> {
        self.list.run(input, ctx, |rng| self.donors.pick(rng))
    }
}

impl<C: SeqContext<Item: Clone>> SeqMutator<C> for ListMutator<'_> {
    type Output = Option<SeqEdit>;

    fn mutate_sequence(
        &mut self,
        input: &mut Vec<C::Item>,
        ctx: &mut C,
    ) -> Result<Self::Output, C::Error> {
        self.run(input, ctx, |_| Ok(None))
    }
}

impl ListMutator<'_> {
    fn run<'a, C: SeqContext<Item: Clone + 'a>>(
        &self,
        input: &mut Vec<C::Item>,
        ctx: &mut C,
        pick: impl FnOnce(&mut dyn RngCore) -> Result<Option<&'a [C::Item]>, C::Error>,
    ) -> Result<Option<SeqEdit>, C::Error> {
        let Some(&op) = weighted_pick(self.weights, &mut ctx.rng()) else {
            return Ok(None);
        };
        let Some(edit) = self.sample(op, input.len(), &mut ctx.rng()) else {
            return Ok(None);
        };
        match edit {
            SeqEdit::Splice | SeqEdit::Interleave => {
                let mut rng = ctx.rng();
                let donor = pick(&mut rng)?.filter(|d| !d.is_empty());
                if edit == SeqEdit::Splice {
                    let len = input.len();
                    let head = random_range(len, &mut rng);
                    let tail = random_range(donor.map_or(len, <[_]>::len), &mut rng);
                    if donor.is_none()
                        && head.len() + tail.len() == len
                        && (head.is_empty() || head.start == 0)
                        && (tail.is_empty() || tail.start == head.len())
                    {
                        return Ok(None);
                    }
                    *input = [&input[head], &donor.unwrap_or(input)[tail]].concat();
                } else if let Some(donor) = donor {
                    let mut changed = donor.len() < input.len();
                    input.truncate(donor.len());
                    for (item, other) in input.iter_mut().zip(donor) {
                        if !rng.random::<bool>() {
                            item.clone_from(other);
                            changed = true;
                        }
                    }
                    if !changed {
                        return Ok(None);
                    }
                } else {
                    return Ok(None);
                }
            }
            SeqEdit::Item(i) => {
                if !Local::Item(i).mutate_sequence(input, ctx)? {
                    return Ok(None);
                }
            }
            SeqEdit::Replace(ref range) if range.len() == 1 => {
                if !Local::Replace(range.start).mutate_sequence(input, ctx)? {
                    return Ok(None);
                }
            }
            SeqEdit::Replace(ref range) => {
                // Keep the original tail for rollback while the prefix grows in place.
                let tail = input.split_off(range.start);
                for _ in 0..range.len() {
                    let result = Local::Append.mutate_sequence(input, ctx);
                    if !matches!(result, Ok(true)) {
                        input.truncate(range.start);
                        input.extend(tail);
                        return result.map(|_| None);
                    }
                }
                input.extend(tail.into_iter().skip(range.len()));
            }
            SeqEdit::Structural(edit) => edit.apply(input),
        }
        Ok(Some(edit))
    }
}

/// Draw a possibly empty range inside `0..len` that can end at `len`. `len` must be nonzero.
fn random_range(len: usize, rng: &mut dyn RngCore) -> Range<usize> {
    let start = rng.random_range(0..len);
    let end = rng.random_range(start..=len);
    start..end
}

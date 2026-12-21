use super::{ListMutator, SeqEdit, interleave, splice, weighted_pick};
use rand::RngCore;

/// Lends a second sequence to a mutation strategy.
pub trait DonorPool<T> {
    /// Lookup failure.
    type Error;

    /// A missing or empty donor makes the default strategy reuse the input.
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
        let range = match *self {
            Self::Append => input.len()..input.len(),
            Self::Replace(i) if i < input.len() => i..i + 1,
            Self::Item(i) if i < input.len() => {
                let (prefix, rest) = input.split_at_mut(i);
                return ctx.mutate_item(prefix, &mut rest[0]);
            }
            _ => return Ok(false),
        };
        let Some(batch) = fresh(ctx, &input[..range.start])? else {
            return Ok(false);
        };
        input.splice(range, batch);
        Ok(true)
    }
}

fn fresh<C: SeqContext>(
    ctx: &mut C,
    prefix: &[C::Item],
) -> Result<Option<<C::Batch as IntoIterator>::IntoIter>, C::Error> {
    let batch = ctx.fresh(prefix)?.into_iter();
    let valid = (1..=ctx.max_batch_len()).contains(&batch.len());
    Ok(valid.then_some(batch))
}

/// Weighted list mutation with lazy donor selection.
pub struct Corpus<'a, P> {
    /// Operation weights and repeat range.
    pub list: ListMutator<'a>,
    /// Queried only for splice and interleave on nonempty input.
    pub donors: &'a mut P,
}

impl<C, P> SeqMutator<C> for Corpus<'_, P>
where
    C: SeqContext,
    C::Item: Clone,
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
                let donor = pick(&mut rng)?.filter(|d| !d.is_empty()).unwrap_or(input);
                *input = if edit == SeqEdit::Splice {
                    splice(input, donor, &mut rng)
                } else {
                    interleave(input, donor, &mut rng)
                };
            }
            SeqEdit::Item(i) => {
                if !Local::Item(i).mutate_sequence(input, ctx)? {
                    return Ok(None);
                }
            }
            SeqEdit::Replace(ref range) if !range.is_empty() => {
                // Stage batches so a later failure cannot commit a partial replacement.
                let mut out = Vec::with_capacity(input.len());
                out.extend_from_slice(&input[..range.start]);
                for _ in range.clone() {
                    let Some(batch) = fresh(ctx, &out)? else {
                        return Ok(None);
                    };
                    out.extend(batch);
                }
                out.extend(input.drain(range.end..));
                *input = out;
            }
            SeqEdit::Structural(edit) => edit.apply(input),
            SeqEdit::Replace(_) | SeqEdit::ZeroRepeat => {}
        }
        Ok(Some(edit))
    }
}

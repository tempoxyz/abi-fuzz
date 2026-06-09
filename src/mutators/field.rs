//! Generic weighted field mutation for caller-owned structs.

use crate::mutators::seq::weighted_pick;
use rand::RngCore;

/// Selects one configured field/action and lets the caller mutate it.
#[derive(Debug, Clone)]
pub struct FieldMutator<'a, F> {
    /// Weighted fields/actions to choose from.
    pub weights: &'a [(F, u32)],
}

impl<'a, F> FieldMutator<'a, F> {
    /// Create a field mutator with caller-supplied weights.
    pub const fn new(weights: &'a [(F, u32)]) -> Self {
        Self { weights }
    }
}

impl<F: Copy> FieldMutator<'_, F> {
    /// Pick one configured field/action and apply `mutate` to `target`.
    ///
    /// Returns the selected field/action, or `None` when `weights` is empty or
    /// invalid.
    pub fn mutate<T, E>(
        &self,
        target: &mut T,
        rng: &mut dyn RngCore,
        mut mutate: impl FnMut(F, &mut T, &mut dyn RngCore) -> Result<(), E>,
    ) -> Result<Option<F>, E> {
        let Some(field) = weighted_pick(self.weights, rng).copied() else {
            return Ok(None);
        };
        mutate(field, target, rng)?;
        Ok(Some(field))
    }
}

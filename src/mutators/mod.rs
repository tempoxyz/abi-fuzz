//! Built-in [`Mutator`] implementations.
//!
//! - [`RecursiveMutator`] — type-driven havoc on a [`DynSolValue`] tree.
//! - [`SpliceMutator`] — Nautilus-style typed subtree splice from a dictionary.
//! - [`ScheduledMutator`] — LibAFL-style composer that picks N inner mutators
//!   per call.
//!
//! All implementations are optional — bring your own by `impl Mutator for
//! YourThing`. The byte-level havoc primitives in [`havoc`] and the
//! sequence-level operations in [`seq`] are reusable building blocks that any
//! custom mutator can compose.

use crate::Mutator;
use alloy_dyn_abi::{DynSolType, DynSolValue};
use rand::{Rng, RngCore};
use std::ops::RangeInclusive;

mod abi;
mod field;
pub mod havoc;
pub mod leaf;
mod recursive;
pub mod seq;
mod splice;

pub use abi::{AbiMutator, IdRemap};
pub use field::FieldMutator;
pub use recursive::{
    DEFAULT_MAX_ARRAY_LEN, RecursiveMutator, mutate_address, mutate_fixed_bytes, mutate_int,
    mutate_uint,
};
pub use splice::SpliceMutator;

/// Composite mutator: pick a uniformly random number of inner mutators per call,
/// in `rounds`, and apply each at a uniformly random position.
///
/// LibAFL's `StdScheduledMutator` in 30 lines. Build your own scheduler by
/// implementing [`Mutator`] directly if you want weighted picks, MOpt-style
/// learning, etc.
pub struct ScheduledMutator {
    /// Inner mutators (boxed so different concrete types can be mixed).
    pub stages: Vec<Box<dyn Mutator>>,
    /// Inclusive range of how many mutations to apply per call.
    pub rounds: RangeInclusive<u32>,
}

impl std::fmt::Debug for ScheduledMutator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScheduledMutator")
            .field("stages", &self.stages.len())
            .field("rounds", &self.rounds)
            .finish()
    }
}

impl Mutator for ScheduledMutator {
    fn mutate(
        &mut self,
        ty: &DynSolType,
        mut value: DynSolValue,
        rng: &mut dyn RngCore,
    ) -> DynSolValue {
        if self.stages.is_empty() {
            return value;
        }
        let n = rng.random_range(*self.rounds.start()..=*self.rounds.end());
        for _ in 0..n {
            let i = rng.random_range(0..self.stages.len());
            value = self.stages[i].mutate(ty, value, rng);
        }
        value
    }
}

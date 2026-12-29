//! Built-in [`Mutator`]s and building blocks for custom ones.
//!
//! - [`RecursiveMutator`] — type-driven mutation of a value tree, with a hook at every node.
//! - [`SpliceMutator`] — replaces a node with a same-typed [`Dictionary`](crate::Dictionary) value.
//! - [`ScheduledMutator`] — LibAFL-style composer applying random stages for random rounds.
//! - Leaf mutations such as [`mutate_uint`], [`havoc`] byte ops and [`seq`] list edits.

use crate::Mutator;
use alloy_dyn_abi::{DynSolType, DynSolValue};
use rand::{Rng, RngCore};
use std::ops::RangeInclusive;

mod abi;
mod field;
pub mod havoc;
mod leaf;
mod recursive;
pub mod seq;
mod splice;

pub use abi::{AbiMutator, IdRemap};
pub use field::FieldMutator;
pub use leaf::{
    mutate_address, mutate_bytes, mutate_fixed_bytes, mutate_function, mutate_int, mutate_string,
    mutate_uint,
};
pub use recursive::{DEFAULT_MAX_DYN_LEN, NoHook, RecursiveMutator};
pub use splice::SpliceMutator;

/// Applies a random number of rounds in `rounds`, each with a random stage, like LibAFL's
/// `StdScheduledMutator`. Returns whether any stage wrote.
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
    fn mutate(&mut self, ty: &DynSolType, value: &mut DynSolValue, rng: &mut dyn RngCore) -> bool {
        if self.stages.is_empty() {
            return false;
        }
        let n = rng.random_range(*self.rounds.start()..=*self.rounds.end());
        let mut wrote = false;
        for _ in 0..n {
            let i = rng.random_range(0..self.stages.len());
            wrote |= self.stages[i].mutate(ty, value, rng);
        }
        wrote
    }
}

//! Built-in [`Mutator`] implementations.
//!
//! - [`RecursiveMutator`] — type-driven havoc on a [`DynSolValue`] tree, with
//!   a hook that can take over at any node.
//! - [`SpliceMutator`] — Nautilus-style typed subtree splice from a dictionary.
//! - [`ScheduledMutator`] — LibAFL-style composer that picks N inner mutators
//!   per call.
//!
//! All implementations are optional — bring your own by `impl Mutator for
//! YourThing`. The leaf mutations ([`mutate_uint`], [`mutate_int`],
//! [`mutate_address`], [`mutate_fixed_bytes`], [`mutate_function`],
//! [`mutate_bytes`], [`mutate_string`]), the byte-level havoc primitives in
//! [`havoc`] and the sequence-level operations in [`seq`] are reusable building
//! blocks that any custom mutator can compose.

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
pub use recursive::{DEFAULT_MAX_ARRAY_LEN, DEFAULT_MAX_BYTES_LEN, NoHook, RecursiveMutator};
pub use splice::SpliceMutator;

/// Composite mutator: pick a uniformly random number of inner mutators per call,
/// in `rounds`, and apply each at a uniformly random position.
///
/// [`Mutator::mutate`] returns `true` if any applied stage did.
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
    fn mutate(&mut self, ty: &DynSolType, value: &mut DynSolValue, rng: &mut dyn RngCore) -> bool {
        if self.stages.is_empty() {
            return false;
        }
        let n = rng.random_range(*self.rounds.start()..=*self.rounds.end());
        let mut mutated = false;
        for _ in 0..n {
            let i = rng.random_range(0..self.stages.len());
            mutated |= self.stages[i].mutate(ty, value, rng);
        }
        mutated
    }
}

#[cfg(test)]
mod tests {
    use super::{NoHook, RecursiveMutator, ScheduledMutator};
    use crate::{Mutator, generators::RandomGenerator};
    use alloy_dyn_abi::{DynSolType, DynSolValue};
    use rand::{SeedableRng, rngs::StdRng};

    #[test]
    fn scheduled_mutator_reports_whether_any_stage_wrote() {
        let mut rng = StdRng::seed_from_u64(0);
        let skip = || -> Box<dyn Mutator> { Box::new(NoHook) };
        // `RecursiveMutator` always writes a `bool`.
        let write = || -> Box<dyn Mutator> {
            Box::new(RecursiveMutator::new(RandomGenerator::default(), NoHook))
        };
        for (stages, expected) in [
            (vec![], false),
            (vec![skip(), skip()], false),
            (vec![skip(), write()], true),
        ] {
            let mut scheduler = ScheduledMutator {
                stages,
                rounds: 16..=16,
            };
            let mut value = DynSolValue::Bool(false);
            // Each call almost surely picks the writing stage, and some call
            // almost surely ends on a skipping one.
            for _ in 0..32 {
                assert_eq!(
                    scheduler.mutate(&DynSolType::Bool, &mut value, &mut rng),
                    expected
                );
            }
            assert!(expected || value == DynSolValue::Bool(false));
        }
    }
}

//! ABI argument mutation helpers.

use crate::Mutator;
use alloy_dyn_abi::{DynSolType, DynSolValue, JsonAbiExt};
use alloy_json_abi::Function;
use alloy_primitives::Bytes;
use rand::{Rng, RngCore};
use std::ops::RangeInclusive;

/// Mutates ABI argument values and calldata with a caller-supplied value mutator.
#[derive(Debug, Clone)]
pub struct AbiMutator<M> {
    /// Mutator used for the selected ABI value.
    pub value: M,
    /// Number of argument mutation rounds per call.
    pub rounds: RangeInclusive<usize>,
}

impl<M> AbiMutator<M> {
    /// Create an ABI mutator that mutates one argument per call.
    pub const fn new(value: M) -> Self {
        Self {
            value,
            rounds: 1..=1,
        }
    }

    /// Override the argument mutation round range.
    pub fn with_rounds(mut self, rounds: RangeInclusive<usize>) -> Self {
        self.rounds = rounds;
        self
    }
}

impl<M: Mutator> AbiMutator<M> {
    /// Mutate decoded ABI argument values.
    pub fn mutate_args(
        &mut self,
        types: &[DynSolType],
        mut values: Vec<DynSolValue>,
        rng: &mut dyn RngCore,
    ) -> Vec<DynSolValue> {
        let len = types.len().min(values.len());
        if len == 0 {
            return values;
        }

        let rounds = rng.random_range(self.rounds.clone()).max(1);
        for _ in 0..rounds {
            let idx = rng.random_range(0..len);
            let old = std::mem::replace(&mut values[idx], DynSolValue::Bool(false));
            values[idx] = self.value.mutate(&types[idx], old, rng);
        }
        values
    }

    /// Decode, mutate, and re-encode calldata for `func`.
    ///
    /// `calldata` must include the 4-byte function selector.
    pub fn mutate_calldata(
        &mut self,
        func: &Function,
        calldata: &[u8],
        rng: &mut dyn RngCore,
    ) -> Result<Bytes, String> {
        let args = calldata
            .get(4..)
            .ok_or_else(|| "calldata is shorter than a function selector".to_string())?;
        let values = func.abi_decode_input(args).map_err(|err| err.to_string())?;
        let types = func
            .inputs
            .iter()
            .map(|input| input.selector_type().parse())
            .collect::<Result<Vec<DynSolType>, _>>()
            .map_err(|err| err.to_string())?;
        func.abi_encode_input(&self.mutate_args(&types, values, rng))
            .map(Into::into)
            .map_err(|err| err.to_string())
    }
}

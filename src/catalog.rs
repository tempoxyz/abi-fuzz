use crate::Generator;
use alloy_dyn_abi::{DynSolType, DynSolValue, Result};
use alloy_json_abi::{Function, StateMutability};
use rand::RngCore;
use std::collections::HashMap;

/// ABI functions grouped by selector, including collisions across interfaces.
#[derive(Debug)]
pub struct Catalog<I> {
    calls: Vec<Call<I>>,
    by_selector: HashMap<[u8; 4], Vec<usize>>,
}

impl<I> Catalog<I> {
    /// Preserve registration order. Returns an error for an invalid input type.
    pub fn new(functions: impl IntoIterator<Item = (I, Function)>) -> Result<Self> {
        Self::build(functions, false)
    }

    /// Like [`Self::new`], but stably group state-changing functions before reads.
    pub fn writes_first(functions: impl IntoIterator<Item = (I, Function)>) -> Result<Self> {
        Self::build(functions, true)
    }

    fn build(
        functions: impl IntoIterator<Item = (I, Function)>,
        writes_first: bool,
    ) -> Result<Self> {
        let mut calls = Vec::new();
        for (interface, function) in functions {
            calls.push(Call {
                interface,
                selector: function.selector().0,
                view: matches!(
                    function.state_mutability,
                    StateMutability::View | StateMutability::Pure
                ),
                types: function
                    .inputs
                    .iter()
                    .map(|p| p.selector_type().parse())
                    .collect::<Result<_>>()?,
                function,
            });
        }
        if writes_first {
            calls.sort_by_key(|call| call.view);
        }
        let mut by_selector: HashMap<_, Vec<_>> = HashMap::new();
        for (i, call) in calls.iter().enumerate() {
            by_selector.entry(call.selector).or_default().push(i);
        }
        Ok(Self { calls, by_selector })
    }

    /// All calls in catalog order.
    pub fn calls(&self) -> &[Call<I>] {
        &self.calls
    }

    /// All matches in catalog order, or none for short or unknown calldata.
    pub fn matching(&self, calldata: &[u8]) -> impl Iterator<Item = &Call<I>> + Clone {
        calldata
            .first_chunk::<4>()
            .and_then(|selector| self.by_selector.get(selector))
            .into_iter()
            .flatten()
            .map(|&i| &self.calls[i])
    }
}

/// One ABI function with its input types resolved for repeated generation.
#[derive(Debug)]
pub struct Call<I> {
    /// Caller-defined interface identity.
    pub interface: I,
    /// ABI including parameter names and return types.
    pub function: Function,
    /// Four-byte function selector, not necessarily unique.
    pub selector: [u8; 4],
    /// True for view and pure functions.
    pub view: bool,
    types: Vec<DynSolType>,
}

impl<I> Call<I> {
    /// Generate one value per parameter in ABI order.
    pub fn generate_args(
        &self,
        generator: &mut impl Generator,
        rng: &mut dyn RngCore,
    ) -> Vec<DynSolValue> {
        self.types
            .iter()
            .map(|ty| generator.generate(ty, rng))
            .collect()
    }
}

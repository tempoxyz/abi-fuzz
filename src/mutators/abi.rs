//! ABI argument mutation helpers.

use crate::Mutator;
use alloy_dyn_abi::{DynSolType, DynSolValue, JsonAbiExt};
use alloy_json_abi::Function;
use alloy_primitives::{Bytes, U256};
use rand::{Rng, RngCore};
use std::{collections::BTreeMap, ops::RangeInclusive};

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

/// Repairs top-level uint references as a harness replays an edited sequence.
///
/// Use a fresh map per replay. Visit calls in edited order and pass their original
/// positions from [`ListEdit::origin`](super::seq::ListEdit::origin) to both
/// [`rewrite`](Self::rewrite) before execution and [`record`](Self::record) afterwards.
/// Only producers preceding the consumer in both orders can affect it.
///
/// `TKind` scopes IDs that are unique within a namespace, such as a contract and
/// resource kind. `TSite` must order original calls, including calls within a batch.
#[derive(Debug)]
pub struct IdRemap<TKind, TSite> {
    changed: BTreeMap<(TKind, U256), (TSite, U256)>,
}

impl<TKind, TSite> Default for IdRemap<TKind, TSite> {
    fn default() -> Self {
        Self {
            changed: BTreeMap::new(),
        }
    }
}

impl<TKind: Ord, TSite: Ord> IdRemap<TKind, TSite> {
    /// Whether callers can skip looking up consumer ABIs.
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty()
    }

    /// Pair an original ID with its replayed value. Skip deleted producers.
    /// A repeated producer supersedes its previous copy, including when it
    /// failed (`None`) or returned its old ID.
    pub fn record(&mut self, site: TSite, kind: TKind, old: U256, new: Option<U256>) {
        if let Some(id) = new.filter(|&id| id != old) {
            self.changed.insert((kind, old), (site, id));
        } else {
            self.changed.remove(&(kind, old));
        }
    }

    /// Rewrite each bound uint once. Pass calldata including the selector and
    /// one namespace per argument in ABI order, with `None` for unbound inputs.
    /// Replacements wider than the argument are skipped. Keep the original
    /// bytes on `None` (unchanged, undecodable or failed ABI round-trip).
    pub fn rewrite(
        &self,
        site: TSite,
        function: &Function,
        calldata: &[u8],
        kinds: impl IntoIterator<Item = Option<TKind>>,
    ) -> Option<Bytes> {
        if self.is_empty() {
            return None;
        }
        let Ok(mut args) = function.abi_decode_input(calldata.get(4..)?) else {
            return None;
        };
        let mut rewritten = false;
        let mut kinds = kinds.into_iter();
        for i in 0..args.len() {
            let kind = kinds.next().flatten();
            let DynSolValue::Uint(id, bits) = args[i] else {
                continue;
            };
            // Alloy can round-trip dirty high bits on narrow integers.
            if id.bit_len() > bits {
                return None;
            }
            let Some((producer, new)) = kind.and_then(|kind| self.changed.get(&(kind, id))) else {
                continue;
            };
            // Only already replayed producers are recorded. Check original order too.
            if producer >= &site || new.bit_len() > bits {
                continue;
            }
            if !rewritten
                && !function
                    .abi_encode_input(&args)
                    .is_ok_and(|bytes| bytes == calldata)
            {
                return None;
            }
            args[i] = DynSolValue::Uint(*new, bits);
            rewritten = true;
        }
        if !rewritten {
            return None;
        }
        Some(
            function
                .abi_encode_input(&args)
                .expect("only in-range uint values changed")
                .into(),
        )
    }
}

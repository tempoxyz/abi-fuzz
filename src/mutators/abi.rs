//! ABI argument reference repair.

use crate::Call;
use alloy_dyn_abi::DynSolValue;
use alloy_primitives::{Bytes, U256};
use std::collections::BTreeMap;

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
    pub fn rewrite<I>(
        &self,
        site: TSite,
        call: &Call<I>,
        calldata: &[u8],
        kinds: impl IntoIterator<Item = Option<TKind>>,
    ) -> Option<Bytes> {
        if self.is_empty() {
            return None;
        }
        let Ok(mut args) = call.decode(calldata) else {
            return None;
        };
        let mut rewritten = false;
        let mut kinds = kinds.into_iter();
        for i in 0..args.as_tuple()?.len() {
            let kind = kinds.next().flatten();
            let DynSolValue::Uint(id, bits) = args.as_tuple()?[i] else {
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
            if !rewritten && *call.encode(&args).ok()? != calldata {
                return None;
            }
            if let DynSolValue::Tuple(values) = &mut args {
                values[i] = DynSolValue::Uint(*new, bits);
            }
            rewritten = true;
        }
        if !rewritten {
            return None;
        }
        call.encode(&args).ok()
    }
}

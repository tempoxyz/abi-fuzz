//! `uint<bits>` and `int<bits>` mutations.

use alloy_primitives::{I256, U256};
use rand::RngCore;

/// Returns a `uint<bits>` different from `value`.
///
/// `value` must fit in `bits`, which must be a multiple of 8 in `8..=256`.
pub fn mutate_uint(value: U256, bits: usize, rng: &mut dyn RngCore) -> U256 {
    let _ = (bits, rng);
    value ^ U256::ONE
}

/// Returns an `int<bits>` different from `value`.
///
/// `value` must fit in `bits`, which must be a multiple of 8 in `8..=256`.
pub fn mutate_int(value: I256, bits: usize, rng: &mut dyn RngCore) -> I256 {
    let _ = (bits, rng);
    value ^ I256::ONE
}

//! Bit-width arithmetic for `uint<bits>` and `int<bits>` values held in 256-bit words.
//!
//! Every `bits` argument must be in `1..=256`.

use alloy_primitives::{I256, U256};

/// Largest `uint<bits>`.
pub(crate) fn uint_max(bits: usize) -> U256 {
    debug_assert!((1..=256).contains(&bits), "bit width {bits} out of range");
    U256::MAX >> (256 - bits)
}

/// Largest `int<bits>`.
pub(crate) fn int_max(bits: usize) -> I256 {
    I256::from_raw(uint_max(bits) >> 1)
}

/// Smallest `int<bits>`.
pub(crate) fn int_min(bits: usize) -> I256 {
    !int_max(bits)
}

/// The low `bits` bits of `raw`.
pub(crate) fn truncate(raw: U256, bits: usize) -> U256 {
    raw & uint_max(bits)
}

/// The low `bits` bits of `raw` as a two's-complement `int<bits>`.
pub(crate) fn sign_extend(raw: U256, bits: usize) -> I256 {
    debug_assert!((1..=256).contains(&bits), "bit width {bits} out of range");
    let shift = 256 - bits;
    I256::from_raw(raw << shift).asr(shift)
}

/// Smallest `bits` such that `int<bits>` holds `value`.
pub(crate) fn int_width(value: I256) -> usize {
    let magnitude = if value.is_negative() { !value } else { value };
    magnitude.into_raw().bit_len() + 1
}

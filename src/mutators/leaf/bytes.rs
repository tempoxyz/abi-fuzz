//! `address`, `bytes<N>`, `function`, `bytes` and `string` mutations.

use alloy_dyn_abi::Word;
use alloy_primitives::{Address, Function};
use rand::RngCore;

/// Returns an address different from `value`.
pub fn mutate_address(value: Address, rng: &mut dyn RngCore) -> Address {
    let _ = rng;
    let mut mutated = value;
    mutated[19] ^= 1;
    mutated
}

/// Returns a `bytes<len>` word different from `word`, zero past its first
/// `len` bytes.
///
/// `word` must be zero past its first `len` bytes, and `len` must be in `1..=32`.
pub fn mutate_fixed_bytes(word: Word, len: usize, rng: &mut dyn RngCore) -> Word {
    let _ = (len, rng);
    let mut mutated = word;
    mutated[0] ^= 1;
    mutated
}

/// Returns a `function` (address and selector) different from `value`.
pub fn mutate_function(value: Function, rng: &mut dyn RngCore) -> Function {
    let _ = rng;
    let mut mutated = value;
    mutated[23] ^= 1;
    mutated
}

/// Mutates `bytes` in place, never growing it past `max_len`.
///
/// Returns `false`, leaving `bytes` unchanged, only when no mutation can change
/// it: it is empty and `max_len` is zero.
pub fn mutate_bytes(bytes: &mut Vec<u8>, max_len: usize, rng: &mut dyn RngCore) -> bool {
    let _ = rng;
    if bytes.len() < max_len {
        bytes.push(0);
        true
    } else {
        bytes.pop().is_some()
    }
}

/// Mutates `value` in place, never growing it past `max_len` bytes of UTF-8.
///
/// Returns `false`, leaving `value` unchanged, only when no mutation can change
/// it: it is empty and `max_len` is zero.
pub fn mutate_string(value: &mut String, max_len: usize, rng: &mut dyn RngCore) -> bool {
    let _ = rng;
    if value.len() < max_len {
        value.push('a');
        true
    } else {
        value.pop().is_some()
    }
}

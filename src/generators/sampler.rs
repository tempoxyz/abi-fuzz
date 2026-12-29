//! Per-type sampling building blocks.
//!
//! Use these to implement your own [`Generator`](crate::Generator) without re-deriving
//! bit-width math, UTF-8 generation, two's-complement masking, etc.
//!
//! Each function takes a [`RngCore`] directly and returns a primitive value.
//! For full type dispatch (composites, arrays, structs) use
//! [`Generator::generate`](crate::Generator::generate) on
//! [`crate::generators::RandomGenerator`] — that is the single canonical entry
//! point. Custom generators that want to override only specific types should
//! hold a [`crate::generators::RandomGenerator`] field and delegate to it.

use crate::width;
use alloy_primitives::{Address, B256, Function as SolFunction, I256, U256};
use rand::{Rng, RngCore};

/// Sample a uniform random `bool`.
pub fn sample_bool(rng: &mut dyn RngCore) -> bool {
    rng.random()
}

/// Sample a uniform random 32-byte word.
pub fn sample_word(rng: &mut dyn RngCore) -> B256 {
    let mut buf = [0u8; 32];
    rng.fill_bytes(&mut buf);
    B256::from(buf)
}

/// Sample a uniform random address.
pub fn sample_address(rng: &mut dyn RngCore) -> Address {
    let mut buf = [0u8; 20];
    rng.fill_bytes(&mut buf);
    Address::from(buf)
}

/// Sample a uniform random Solidity `function` (24 raw bytes).
pub fn sample_function(rng: &mut dyn RngCore) -> SolFunction {
    let mut buf = [0u8; 24];
    rng.fill_bytes(&mut buf);
    SolFunction::from(buf)
}

/// Sample a `uint<bits>` uniformly over its full range. `bits` must be in `8..=256`.
pub fn sample_uint(bits: usize, rng: &mut dyn RngCore) -> U256 {
    debug_assert!((8..=256).contains(&bits));
    width::truncate(U256::from_be_bytes(sample_word(rng).0), bits)
}

/// Sample an `int<bits>` uniformly over its full range. `bits` must be in `8..=256`.
pub fn sample_int(bits: usize, rng: &mut dyn RngCore) -> I256 {
    debug_assert!((8..=256).contains(&bits));
    width::sign_extend(U256::from_be_bytes(sample_word(rng).0), bits)
}

/// Sample a `uint<bits>` log-uniformly: pick a bit-width `b ∈ [0, bits]`
/// uniformly, then sample uniformly in `[0, 2^b)`. Each magnitude bucket gets
/// similar mass — much friendlier to bug-finding than full-range uniform.
/// `bits` must be at most 256; `0` always yields zero.
pub fn sample_uint_log_uniform(bits: usize, rng: &mut dyn RngCore) -> U256 {
    debug_assert!(bits <= 256);
    let drawn_bits = rng.random_range(0..=bits);
    if drawn_bits == 0 {
        return U256::ZERO;
    }
    width::truncate(U256::from_be_bytes(sample_word(rng).0), drawn_bits)
}

/// Sample an `int<bits>` log-uniformly. A magnitude `m` is drawn via
/// [`sample_uint_log_uniform`] of width `bits - 1`, then the result is `m` or
/// `-m - 1` with 50% probability each, so both `intN::MIN` and `intN::MAX` are
/// reachable and every magnitude class is equally likely on either sign.
pub fn sample_int_log_uniform(bits: usize, rng: &mut dyn RngCore) -> I256 {
    debug_assert!((1..=256).contains(&bits));
    let magnitude = I256::from_raw(sample_uint_log_uniform(bits - 1, rng));
    if rng.random() { magnitude } else { !magnitude }
}

/// Sample `bytes<n>` (1..=32) uniformly. Trailing bytes are zeroed to match `n`.
pub fn sample_fixed_bytes(n: usize, rng: &mut dyn RngCore) -> B256 {
    debug_assert!((1..=32).contains(&n));
    let mut w = sample_word(rng);
    for b in &mut w.0[n..] {
        *b = 0;
    }
    w
}

/// Sample dynamic `bytes` of length in `0..=max_len`.
pub fn sample_bytes(max_len: usize, rng: &mut dyn RngCore) -> Vec<u8> {
    let len = rng.random_range(0..=max_len);
    let mut buf = vec![0u8; len];
    rng.fill_bytes(&mut buf);
    buf
}

/// Sample a `string` of `0..=max_len` UTF-8 bytes. Chars are 80% printable ASCII, 12% 2-byte,
/// 5% 3-byte and 3% 4-byte, uniform over each width's scalars and narrowed to fit the length.
pub fn sample_string(max_len: usize, rng: &mut dyn RngCore) -> String {
    let len = rng.random_range(0..=max_len);
    let mut s = String::with_capacity(len);
    while s.len() < len {
        let width = match rng.random_range(0u8..100) {
            0..80 => 1,
            80..92 => 2,
            92..97 => 3,
            _ => 4,
        };
        let codepoint: u32 = match width.min(len - s.len()) {
            1 => rng.random_range(0x20..0x7f),
            2 => rng.random_range(0x80..0x800),
            // Skips the surrogates U+D800..=U+DFFF.
            3 => match rng.random_range(0x800..0xf800) {
                c @ ..0xd800 => c,
                c => c + 0x800,
            },
            _ => rng.random_range(0x10000..=0x10ffff),
        };
        if let Some(ch) = char::from_u32(codepoint) {
            s.push(ch);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::sample_string;
    use rand::{SeedableRng, rngs::StdRng};
    use test_case::test_case;

    #[test_case(0)]
    #[test_case(1)]
    #[test_case(2)]
    #[test_case(3)]
    #[test_case(4)]
    #[test_case(96)]
    fn strings_stay_within_max_len_bytes(max_len: usize) {
        let mut rng = StdRng::seed_from_u64(0);
        for _ in 0..2_000 {
            assert!(sample_string(max_len, &mut rng).len() <= max_len);
        }
    }

    #[test]
    fn strings_reach_four_byte_chars_without_a_surrogate_spike() {
        let mut rng = StdRng::seed_from_u64(0);
        let all: String = (0..2_000).map(|_| sample_string(96, &mut rng)).collect();
        assert!(all.chars().any(|c| c.len_utf8() == 4));
        assert!(all.matches('\u{e000}').count() <= 2);
    }
}

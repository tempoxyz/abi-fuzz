//! Byte-level mutation primitives.
//!
//! Functions here operate on `&mut [u8]` and rely on the caller to interpret the
//! mutated bytes as the target type (uint, int, address, fixed bytes, etc.).
//!
//! AFL / LibAFL-style havoc:
//! - [`bit_flip`] — flip a single random bit (LibAFL `BitFlip`).
//! - [`interesting_byte`] / [`interesting_word`] / [`interesting_dword`] /
//!   [`interesting_qword`] / [`interesting_dqword`] / [`interesting_oword`] —
//!   splice a value from a curated table of "interesting"
//!   8 / 16 / 32 / 64 / 128 / 256-bit constants ([`INTERESTING_8`],
//!   [`INTERESTING_16`], [`INTERESTING_32`], [`INTERESTING_64`],
//!   [`INTERESTING_128`], [`interesting_256_constants`]).
//! - [`arith`] — add or subtract a small constant `delta ∈ [1, 35]` to a random
//!   byte (AFL ARITH8/ARITH16 stage). Subsumes a single-step inc/dec mutator.
//! - [`boundary`] — overwrite the slice with a "boundary" pattern (all-zero,
//!   all-ones, all-`0x80`, single-bit-on, single-bit-off, etc.).
//! - [`resample`] — replace the slice with fresh random bytes; the simplest
//!   havoc operation.
//!
//! Echidna-flavoured extras:
//! - [`interesting_pow2`] / [`echidna_pow2_constants`] — splice a 32-byte
//!   `2^n` / `2^n ± 1` staple from Echidna's `dictFreq` dictionary; the values
//!   that overflow / saturate near solidity's uint/int boundaries.
//!
//! All functions return `true` on success and `false` when the input slice is
//! too short for the requested operation. Callers decide whether to retry, fall
//! back to a smaller mutator, or bubble the failure up.

use rand::{Rng, RngCore, seq::IndexedRandom};

/// Curated 8-bit boundary values (LibAFL `INTERESTING_8`).
pub const INTERESTING_8: &[i8] = &[-128, -1, 0, 1, 16, 32, 64, 100, 127];

/// Curated 16-bit boundary values (LibAFL `INTERESTING_16`).
pub const INTERESTING_16: &[i16] = &[
    -128, -1, 0, 1, 16, 32, 64, 100, 127, -32768, -129, 128, 255, 256, 512, 1000, 1024, 4096, 32767,
];

/// Curated 32-bit boundary values (LibAFL `INTERESTING_32`).
pub const INTERESTING_32: &[i32] = &[
    -128,
    -1,
    0,
    1,
    16,
    32,
    64,
    100,
    127,
    -32768,
    -129,
    128,
    255,
    256,
    512,
    1000,
    1024,
    4096,
    32767,
    -2147483648,
    -100663046,
    -32769,
    32768,
    65535,
    65536,
    100663045,
    2147483647,
];

/// Curated 64-bit boundary values: classic LibAFL extras plus the 32-bit table
/// promoted into 64-bit space.
pub const INTERESTING_64: &[i64] = &[
    0,
    1,
    -1,
    i64::MAX,
    i64::MIN,
    i64::MAX - 1,
    i64::MIN + 1,
    i32::MAX as i64,
    i32::MIN as i64,
    u32::MAX as i64,
    u16::MAX as i64,
    u8::MAX as i64,
    1 << 16,
    1 << 32,
    1 << 48,
    -(1 << 16),
    -(1 << 32),
    -(1 << 48),
];

/// Curated 128-bit boundary values: classic boundaries plus the 64-bit table
/// promoted into 128-bit space. Useful for `uint128` / `int128` parameters and
/// any 16-byte sub-slice of a wider Solidity word.
pub const INTERESTING_128: &[i128] = &[
    0,
    1,
    -1,
    i128::MAX,
    i128::MIN,
    i128::MAX - 1,
    i128::MIN + 1,
    i64::MAX as i128,
    i64::MIN as i128,
    u64::MAX as i128,
    u32::MAX as i128,
    u16::MAX as i128,
    u8::MAX as i128,
    1 << 32,
    1 << 64,
    1 << 96,
    1 << 120,
    -(1 << 32),
    -(1 << 64),
    -(1 << 96),
];

/// Curated 256-bit boundary values, big-endian. Lazily computed once and
/// reused.
///
/// Includes:
/// - `0`, `1`, `U256::MAX` (== `-1` as `int256`)
/// - `I256::MAX` / `I256::MIN` and their off-by-ones
/// - `uN::MAX` for `N ∈ {8, 16, 32, 64, 128}` (boundaries of narrower types
///   when promoted into a 256-bit slot)
/// - `1 << n` for `n ∈ {32, 64, 96, 128, 160, 192, 224}` (powers of two at
///   common Solidity sub-word boundaries; `1 << 160` is the address/word
///   boundary)
pub fn interesting_256_constants() -> &'static [[u8; 32]] {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Vec<[u8; 32]>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let mut out = Vec::new();

        // 0, 1, U256::MAX (== -1 as int256)
        out.push([0u8; 32]);
        let mut one = [0u8; 32];
        one[31] = 1;
        out.push(one);
        out.push([0xffu8; 32]);

        // I256::MAX = 0x7fff..ff and the wraparound off-by-ones.
        let mut i_max = [0xffu8; 32];
        i_max[0] = 0x7f;
        out.push(i_max);
        let mut i_max_minus1 = i_max;
        i_max_minus1[31] = 0xfe;
        out.push(i_max_minus1);

        // I256::MIN = 0x8000..00 and +1.
        let mut i_min = [0u8; 32];
        i_min[0] = 0x80;
        out.push(i_min);
        let mut i_min_plus1 = i_min;
        i_min_plus1[31] = 0x01;
        out.push(i_min_plus1);

        // u8/u16/u32/u64/u128 max in the low bytes of a 256-bit slot.
        for &n in &[8usize, 16, 32, 64, 128] {
            let mut v = [0u8; 32];
            for b in 0..n {
                let i = 31 - b / 8;
                v[i] |= 1 << (b % 8);
            }
            out.push(v);
        }

        // 1 << n at common sub-word boundaries (160 = address/word boundary).
        for &n in &[32usize, 64, 96, 128, 160, 192, 224] {
            let mut v = [0u8; 32];
            v[31 - n / 8] = 1 << (n % 8);
            out.push(v);
        }

        out
    })
}

/// Echidna staples: `2^n`, `2^n - 1`, `2^n + 1` for `n ∈ [3, 255]`.
///
/// Lazily computed once and reused. These are the values that overflow / saturate
/// near solidity's uint/int boundaries — Echidna ships them in `echidna.yaml`'s
/// `dictFreq`.
pub fn echidna_pow2_constants() -> &'static [[u8; 32]] {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Vec<[u8; 32]>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let mut out = Vec::with_capacity(253 * 3);
        for n in 3..=255u32 {
            // 2^n
            let mut v = [0u8; 32];
            let byte = (n / 8) as usize;
            let bit = n % 8;
            // index from the back since we're representing big-endian numbers
            v[31 - byte] = 1 << bit;
            // 2^n
            out.push(v);
            // 2^n - 1: lower n bits all set
            let mut minus1 = [0u8; 32];
            for b in 0..n {
                let i = 31 - (b as usize / 8);
                minus1[i] |= 1 << (b % 8);
            }
            out.push(minus1);
            // 2^n + 1: 2^n with bit 0 set
            let mut plus1 = v;
            plus1[31] |= 1;
            out.push(plus1);
        }
        out
    })
}

/// Flip one random bit in `bytes`. Returns `false` if `bytes` is empty.
pub fn bit_flip(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let bit_index = rng.random_range(0..(bytes.len() * 8));
    bytes[bit_index / 8] ^= 1 << (bit_index % 8);
    true
}

/// Replace one random byte with a value from [`INTERESTING_8`].
pub fn interesting_byte(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let index = rng.random_range(0..bytes.len());
    let val = *INTERESTING_8.choose(rng).expect("non-empty") as u8;
    bytes[index] = val;
    true
}

/// Replace a random 2-byte (big-endian) window with a value from [`INTERESTING_16`].
pub fn interesting_word(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.len() < 2 {
        return false;
    }
    let index = rng.random_range(0..=bytes.len() - 2);
    let val = *INTERESTING_16.choose(rng).expect("non-empty") as u16;
    bytes[index..index + 2].copy_from_slice(&val.to_be_bytes());
    true
}

/// Replace a random 4-byte (big-endian) window with a value from [`INTERESTING_32`].
pub fn interesting_dword(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let index = rng.random_range(0..=bytes.len() - 4);
    let val = *INTERESTING_32.choose(rng).expect("non-empty") as u32;
    bytes[index..index + 4].copy_from_slice(&val.to_be_bytes());
    true
}

/// Replace a random 8-byte (big-endian) window with a value from [`INTERESTING_64`].
pub fn interesting_qword(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.len() < 8 {
        return false;
    }
    let index = rng.random_range(0..=bytes.len() - 8);
    let val = *INTERESTING_64.choose(rng).expect("non-empty") as u64;
    bytes[index..index + 8].copy_from_slice(&val.to_be_bytes());
    true
}

/// Replace a random 16-byte (big-endian) window with a value from [`INTERESTING_128`].
pub fn interesting_dqword(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.len() < 16 {
        return false;
    }
    let index = rng.random_range(0..=bytes.len() - 16);
    let val = *INTERESTING_128.choose(rng).expect("non-empty") as u128;
    bytes[index..index + 16].copy_from_slice(&val.to_be_bytes());
    true
}

/// Splice a 32-byte boundary value from [`interesting_256_constants`] over the
/// slice.
///
/// When `bytes.len() < 32`, the rightmost `bytes.len()` bytes of the staple are
/// copied (i.e. lower-order bytes for big-endian inputs).
pub fn interesting_oword(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let table = interesting_256_constants();
    let pick = table.choose(rng).expect("non-empty");
    let len = bytes.len();
    let n = len.min(32);
    bytes[len - n..].copy_from_slice(&pick[32 - n..]);
    true
}

/// Splice a 32-byte Echidna staple (`2^n`, `2^n ± 1`) over the slice.
///
/// When `bytes.len() < 32`, the rightmost `bytes.len()` bytes of the staple are
/// copied (i.e. lower-order bytes for big-endian inputs).
pub fn interesting_pow2(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let table = echidna_pow2_constants();
    let pick = table.choose(rng).expect("non-empty");
    let len = bytes.len();
    let n = len.min(32);
    bytes[len - n..].copy_from_slice(&pick[32 - n..]);
    true
}

/// Apply a random small additive delta `δ ∈ {±1..=±35}` to a random byte
/// (AFL ARITH8 stage). Carries are *not* propagated — the mutation is local.
///
/// Subsumes the old single-step increment/decrement mutator: when the chosen
/// delta is `±1` and the byte targeted is the least-significant one this is
/// exactly an inc/dec.
pub fn arith(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let index = rng.random_range(0..bytes.len());
    let delta = rng.random_range(1u8..=35);
    if rng.random::<bool>() {
        bytes[index] = bytes[index].wrapping_add(delta);
    } else {
        bytes[index] = bytes[index].wrapping_sub(delta);
    }
    true
}

/// Boundary patterns used by [`boundary`].
const BOUNDARY_PATTERNS: &[(u8, BoundaryKind)] = &[
    (0x00, BoundaryKind::Fill),
    (0xff, BoundaryKind::Fill),
    (0x80, BoundaryKind::Fill),
    (0x7f, BoundaryKind::Fill),
    (0x55, BoundaryKind::Fill), // 0b01010101
    (0xaa, BoundaryKind::Fill), // 0b10101010
    (0x01, BoundaryKind::LowOnly),
    (0xfe, BoundaryKind::Fill),
];

#[derive(Copy, Clone)]
enum BoundaryKind {
    /// Fill the entire slice with the byte.
    Fill,
    /// Zero the slice, then set the least-significant byte to the value.
    LowOnly,
}

/// Overwrite `bytes` with a boundary pattern (all-zero, all-ones, low/high
/// bits, alternating, etc.). Useful as a coarse "interesting value" for words
/// of any width.
pub fn boundary(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let (val, kind) = *BOUNDARY_PATTERNS.choose(rng).expect("non-empty");
    match kind {
        BoundaryKind::Fill => bytes.fill(val),
        BoundaryKind::LowOnly => {
            bytes.fill(0);
            *bytes.last_mut().unwrap() = val;
        }
    }
    true
}

/// Replace `bytes` with fresh random bytes (havoc / resample).
pub fn resample(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    if bytes.is_empty() {
        return false;
    }
    rng.fill_bytes(bytes);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn rng() -> StdRng {
        StdRng::seed_from_u64(0xC0FFEE)
    }

    #[test]
    fn bit_flip_changes_one_bit() {
        let mut buf = [0u8; 32];
        let mut r = rng();
        assert!(bit_flip(&mut buf, &mut r));
        assert_eq!(buf.iter().map(|b| b.count_ones() as u32).sum::<u32>(), 1);
    }

    #[test]
    fn interesting_byte_replaces_byte() {
        let mut buf = [0u8; 8];
        let mut r = rng();
        assert!(interesting_byte(&mut buf, &mut r));
        assert!(
            buf.iter()
                .any(|b| INTERESTING_8.iter().any(|x| *x as u8 == *b))
        );
    }

    #[test]
    fn interesting_word_needs_2_bytes() {
        let mut tiny = [0u8; 1];
        assert!(!interesting_word(&mut tiny, &mut rng()));
        let mut ok = [0u8; 4];
        assert!(interesting_word(&mut ok, &mut rng()));
    }

    #[test]
    fn interesting_dword_needs_4_bytes() {
        let mut tiny = [0u8; 3];
        assert!(!interesting_dword(&mut tiny, &mut rng()));
        let mut ok = [0u8; 8];
        assert!(interesting_dword(&mut ok, &mut rng()));
    }

    #[test]
    fn arith_changes_one_byte() {
        let mut buf = [0u8; 16];
        let mut r = rng();
        assert!(arith(&mut buf, &mut r));
        assert!(buf.iter().any(|b| *b != 0));
    }

    #[test]
    fn boundary_overwrites_with_pattern() {
        let mut buf = [0xCD; 32];
        let mut r = rng();
        assert!(boundary(&mut buf, &mut r));
        assert!(buf.iter().any(|b| *b != 0xCD));
    }

    #[test]
    fn resample_overwrites() {
        let mut buf = [0u8; 32];
        let mut r = rng();
        assert!(resample(&mut buf, &mut r));
        // Astronomically improbable that 32 random bytes are all zero.
        assert!(buf.iter().any(|b| *b != 0));
    }

    #[test]
    fn echidna_pow2_table_has_2n_minus1_plus1_for_each_n() {
        let table = echidna_pow2_constants();
        // (255 - 3 + 1) values of n × 3 entries each.
        assert_eq!(table.len(), 253 * 3);
    }

    #[test]
    fn interesting_pow2_writes_into_short_slice() {
        let mut buf = [0u8; 4];
        let mut r = rng();
        assert!(interesting_pow2(&mut buf, &mut r));
    }

    #[test]
    fn interesting_dqword_needs_16_bytes() {
        let mut tiny = [0u8; 15];
        assert!(!interesting_dqword(&mut tiny, &mut rng()));
        let mut ok = [0u8; 32];
        assert!(interesting_dqword(&mut ok, &mut rng()));
    }

    #[test]
    fn interesting_oword_writes_into_short_slice() {
        let mut buf = [0u8; 8];
        let mut r = rng();
        assert!(interesting_oword(&mut buf, &mut r));
    }

    #[test]
    fn interesting_oword_writes_full_32_bytes() {
        let mut buf = [0u8; 32];
        let mut r = rng();
        assert!(interesting_oword(&mut buf, &mut r));
    }

    #[test]
    fn interesting_256_table_includes_zero_and_max() {
        let table = interesting_256_constants();
        assert!(table.contains(&[0u8; 32]));
        assert!(table.contains(&[0xffu8; 32]));
    }

    #[test]
    fn interesting_128_table_covers_signed_extrema() {
        assert!(INTERESTING_128.contains(&i128::MAX));
        assert!(INTERESTING_128.contains(&i128::MIN));
        assert!(INTERESTING_128.contains(&0));
        assert!(INTERESTING_128.contains(&-1));
    }
}

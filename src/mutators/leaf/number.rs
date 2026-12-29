//! `uint<bits>` and `int<bits>` mutations.

use crate::{mutators::havoc, width};
use alloy_primitives::{I256, U256, U512};
use rand::{Rng, RngCore};

/// Three standard deviations of the Gaussian noise, as fractions of the value.
const THREE_SIGMA_MULTIPLIERS: [f64; 7] = [0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0];

/// Returns a `uint<bits>` different from `value`.
///
/// Applies one uniformly chosen mutation: ±1 or ±1..=35 wrapping within the
/// type, a bit flip, an interesting 1, 2 or 4-byte value over the low bytes,
/// Gaussian scaling saturating at the bounds, a boundary value (0, 1, max,
/// max - 1, 2^k and 2^k ± 1), or a one-bit shift. A mutation that would leave
/// `value` unchanged flips a bit instead.
///
/// `value` must fit in `bits`, which must be a multiple of 8 in `8..=256`.
pub fn mutate_uint(value: U256, bits: usize, rng: &mut dyn RngCore) -> U256 {
    width::truncate(mutate_word(value, bits, false, rng), bits)
}

/// Returns an `int<bits>` different from `value`.
///
/// Applies the mutations of [`mutate_uint`] to the two's-complement bits,
/// except that Gaussian scaling keeps the sign, the boundary values are 0,
/// ±1, MIN, MIN + 1, MAX, MAX - 1, ±2^k and ±(2^k ± 1), the right shift is
/// arithmetic, and the shifts include a wrapping negation.
///
/// `value` must fit in `bits`, which must be a multiple of 8 in `8..=256`.
pub fn mutate_int(value: I256, bits: usize, rng: &mut dyn RngCore) -> I256 {
    width::sign_extend(mutate_word(value.into_raw(), bits, true, rng), bits)
}

/// Returns a word whose low `bits` bits differ from those of `raw`, the word of
/// a `uint<bits>` or, if `signed`, of an `int<bits>`.
fn mutate_word(raw: U256, bits: usize, signed: bool, rng: &mut dyn RngCore) -> U256 {
    // `U256` arithmetic wraps, and so does normalizing the result into the type.
    let candidate = match rng.random_range(0..7u8) {
        // ±1, or ±1..=35 as in AFL's arithmetic stage.
        op @ (0 | 1) => {
            let max_delta: u8 = if op == 0 { 1 } else { 35 };
            let delta = U256::from(rng.random_range(1..=max_delta));
            if rng.random() {
                raw + delta
            } else {
                raw - delta
            }
        }
        // A bit flip, which the fallback below performs.
        2 => raw,
        // An interesting value over 1, 2 or 4 of the low bytes, as many as fit.
        3 => {
            let mut bytes = raw.to_be_bytes::<32>();
            let low = &mut bytes[32 - bits / 8..];
            let widest_fitting = low.len().ilog2().min(2);
            let fits = match rng.random_range(0..=widest_fitting) {
                0 => havoc::interesting_byte(low, rng),
                1 => havoc::interesting_word(low, rng),
                _ => havoc::interesting_dword(low, rng),
            };
            debug_assert!(fits);
            U256::from_be_bytes(bytes)
        }
        // Gaussian noise, with foundry's spreads and approximation of the normal.
        4 => {
            let three_sigma =
                THREE_SIGMA_MULTIPLIERS[rng.random_range(0..THREE_SIGMA_MULTIPLIERS.len())];
            let normal = (0..8).map(|_| rng.random::<f64>()).sum::<f64>() - 4.0;
            let factor = 1.0 + three_sigma / 3.0 * normal;
            // A negative factor falls through to the bit flip, as a factor of 1 does.
            if factor < 0.0 {
                raw
            } else {
                let negative = signed && raw.bit(255);
                let magnitude = if negative { raw.wrapping_neg() } else { raw };
                // `int<bits>` MIN is one further from zero than MAX.
                let limit = width::uint_max(bits - usize::from(signed)) + U256::from(negative);
                // 64 fractional bits hold all of the factor's precision.
                let factor = U256::from((factor * 2f64.powi(64)) as u128);
                let product: U512 = magnitude.widening_mul(factor);
                let scaled = U256::saturating_from(product >> 64).min(limit);
                if negative {
                    scaled.wrapping_neg()
                } else {
                    scaled
                }
            }
        }
        // A boundary value.
        5 => {
            let magnitude_bits = bits - usize::from(signed);
            if rng.random() {
                // `2^bits` wraps to 0 for a uint, and `2^(bits - 1)` is MIN for an int.
                let top = U256::ONE << magnitude_bits;
                let edges = [
                    U256::ZERO,
                    U256::ONE,
                    U256::MAX,
                    top - U256::from(2),
                    top - U256::ONE,
                    top,
                    top + U256::ONE,
                ];
                edges[rng.random_range(0..edges.len())]
            } else {
                let pow2 = U256::ONE << rng.random_range(1..magnitude_bits);
                let near = [pow2 - U256::ONE, pow2, pow2 + U256::ONE][rng.random_range(0..3)];
                if signed && rng.random() {
                    near.wrapping_neg()
                } else {
                    near
                }
            }
        }
        // A one-bit shift or, for an int, a negation.
        _ => match rng.random_range(0..2 + u8::from(signed)) {
            0 => raw << 1,
            1 if signed => I256::from_raw(raw).asr(1).into_raw(),
            1 => raw >> 1,
            _ => raw.wrapping_neg(),
        },
    };
    if width::truncate(candidate, bits) == width::truncate(raw, bits) {
        raw ^ (U256::ONE << rng.random_range(0..bits))
    } else {
        candidate
    }
}

#[cfg(test)]
mod tests {
    use super::{mutate_int, mutate_uint};
    use crate::{
        conforms,
        width::{int_max, int_min, uint_max},
    };
    use alloy_dyn_abi::DynSolValue;
    use alloy_primitives::{I256, U256};
    use rand::{SeedableRng, rngs::StdRng};
    use std::cmp::Ordering;

    const DRAWS: usize = 10_000;

    /// `draws` mutations of `start`, asserting that each conforms to its type and differs from it.
    fn mutations(start: &DynSolValue, draws: usize, rng: &mut StdRng) -> Vec<DynSolValue> {
        let ty = start.as_type().unwrap();
        (0..draws)
            .map(|_| {
                let value = match *start {
                    DynSolValue::Uint(value, bits) => {
                        DynSolValue::Uint(mutate_uint(value, bits, rng), bits)
                    }
                    DynSolValue::Int(value, bits) => {
                        DynSolValue::Int(mutate_int(value, bits, rng), bits)
                    }
                    _ => unreachable!(),
                };
                assert!(
                    conforms(&ty, &value) && value != *start,
                    "{start:?} -> {value:?}"
                );
                value
            })
            .collect()
    }

    fn magnitude(value: &DynSolValue) -> U256 {
        match *value {
            DynSolValue::Uint(value, _) => value,
            DynSolValue::Int(value, _) => value.unsigned_abs(),
            _ => unreachable!(),
        }
    }

    #[test]
    fn mutations_conform_and_differ_at_every_width() {
        let mut rng = StdRng::seed_from_u64(0);
        for bits in (8..=256).step_by(8) {
            let (umax, min, max) = (uint_max(bits), int_min(bits), int_max(bits));
            let uints = [U256::ZERO, U256::ONE, umax, umax - U256::ONE]
                .map(|value| DynSolValue::Uint(value, bits));
            let ints = [
                I256::ZERO,
                I256::ONE,
                I256::MINUS_ONE,
                min,
                min + I256::ONE,
                max,
                max - I256::ONE,
            ]
            .map(|value| DynSolValue::Int(value, bits));
            for start in uints.iter().chain(&ints) {
                mutations(start, 500, &mut rng);
            }
        }
    }

    #[test]
    fn mutations_wrap_cross_zero_and_reach_each_operation() {
        let mut rng = StdRng::seed_from_u64(1);
        for bits in [8, 16, 64, 128, 256] {
            let uint = |value| DynSolValue::Uint(value, bits);
            let int = |value| DynSolValue::Int(value, bits);
            let (umax, min, max) = (uint_max(bits), int_min(bits), int_max(bits));
            // At 256 bits, one operation alone reaches each target from 0x55…55 or -0x2a…aa.
            let pattern = umax / U256::from(3);
            let half = I256::from_raw(pattern >> 1);
            for (start, target) in [
                (uint(U256::ZERO), uint(umax)),
                (uint(umax), uint(U256::ZERO)),
                (uint(umax - U256::ONE), uint(umax)),
                (int(max), int(min)),
                (int(min), int(max)),
                (int(min + I256::ONE), int(min)),
                (int(I256::MINUS_ONE), int(I256::ZERO)),
                (int(I256::MINUS_ONE), int(max)),
                (uint(pattern), uint(pattern + U256::from(35))),
                (uint(pattern), uint(pattern - U256::from(35))),
                (uint(pattern), uint(pattern ^ (U256::ONE << (bits - 1)))),
                (int(I256::ZERO), int(max - I256::ONE)),
                (uint(pattern), uint(pattern << 1)),
                (uint(pattern), uint(pattern >> 1)),
                (int(-half), int((-half).asr(1))),
                (int(-half), int(half)),
            ] {
                let values = mutations(&start, DRAWS, &mut rng);
                assert!(
                    values.contains(&target),
                    "{start:?} never reached {target:?}"
                );
            }
        }
    }

    #[test]
    fn zero_reaches_boundaries_and_interesting_bytes() {
        let mut rng = StdRng::seed_from_u64(2);
        for bits in [8, 256] {
            for start in [
                DynSolValue::Uint(U256::ZERO, bits),
                DynSolValue::Int(I256::ZERO, bits),
            ] {
                let values = mutations(&start, DRAWS, &mut rng);
                // From 0, only a boundary is 2^k + 1 beyond arithmetic's ±35, and only a negated
                // one is negative.
                let boundary = values.iter().any(|value| {
                    let pow2 = magnitude(value) - U256::ONE;
                    pow2 > U256::from(35)
                        && pow2.is_power_of_two()
                        && value.as_int().is_none_or(|(value, _)| value.is_negative())
                });
                // From 0, only an interesting value is 100 shifted by whole bytes.
                let interesting = values.iter().any(|value| {
                    let value = magnitude(value);
                    value >> (value.trailing_zeros() / 8 * 8) == U256::from(100)
                });
                assert!(boundary && interesting, "{start:?}");
            }
        }
    }

    #[test]
    fn gaussian_noise_scales_mid_range_values_up_and_down() {
        let mut rng = StdRng::seed_from_u64(3);
        let pattern = U256::MAX / U256::from(3);
        let word = |value: &DynSolValue| U256::from_be_bytes(value.as_word().unwrap().0);
        for start in [
            DynSolValue::Uint(pattern, 256),
            DynSolValue::Int(-I256::from_raw(pattern >> 1), 256),
        ] {
            let start_word = word(&start);
            // Only scaling lands this close to the start, keeping its sign, while rewriting more
            // than the 4 bytes of a byte write.
            let scaled: Vec<_> = mutations(&start, DRAWS, &mut rng)
                .iter()
                .map(word)
                .filter(|value| {
                    let rewritten = (*value ^ start_word)
                        .to_be_bytes::<32>()
                        .iter()
                        .filter(|&&byte| byte != 0)
                        .count();
                    rewritten > 4 && value.abs_diff(start_word) < pattern / U256::from(16)
                })
                .map(|value| value.cmp(&start_word))
                .collect();
            assert!(
                scaled.contains(&Ordering::Less) && scaled.contains(&Ordering::Greater),
                "{start:?}"
            );
        }
    }
}

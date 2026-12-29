//! `uint<bits>` and `int<bits>` mutations.

use super::write_interesting;
use crate::{mutators::havoc::ARITH_MAX, width};
use alloy_primitives::{I256, U256, U512};
use rand::{Rng, RngCore};

/// Three standard deviations of the Gaussian noise, as fractions of the value.
const THREE_SIGMA_MULTIPLIERS: [f64; 7] = [0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0];

/// Returns a `uint<bits>` different from `value`.
///
/// `value` must fit in `bits`, which must be a multiple of 8 in `8..=256`.
pub fn mutate_uint(value: U256, bits: usize, rng: &mut dyn RngCore) -> U256 {
    width::truncate(mutate_word(value, bits, false, rng), bits)
}

/// Returns an `int<bits>` different from `value`.
///
/// `value` must fit in `bits`, which must be a multiple of 8 in `8..=256`.
pub fn mutate_int(value: I256, bits: usize, rng: &mut dyn RngCore) -> I256 {
    width::sign_extend(mutate_word(value.into_raw(), bits, true, rng), bits)
}

/// Returns a word whose low `bits` bits differ from those of `raw`, the word of
/// a `uint<bits>` or, if `signed`, of an `int<bits>`.
fn mutate_word(raw: U256, bits: usize, signed: bool, rng: &mut dyn RngCore) -> U256 {
    let magnitude_bits = bits - usize::from(signed);
    // One past the largest magnitude: `2^bits` wraps to 0 for a uint, and
    // `2^(bits - 1)` is the magnitude of MIN for an int.
    let top = U256::ONE << magnitude_bits;
    // `U256` arithmetic wraps, and so does normalizing the result into the type.
    let candidate = match rng.random_range(0..7u8) {
        // ±1, or up to ±ARITH_MAX as in AFL's arithmetic stage.
        op @ (0 | 1) => {
            let max_delta = if op == 0 { 1 } else { ARITH_MAX };
            let delta = U256::from(rng.random_range(1..=max_delta));
            if rng.random() {
                raw + delta
            } else {
                raw - delta
            }
        }
        // A bit flip, which the fallback below performs.
        2 => raw,
        3 => {
            let mut bytes = raw.to_be_bytes::<32>();
            write_interesting(&mut bytes[32 - bits / 8..], rng);
            U256::from_be_bytes(bytes)
        }
        // Gaussian noise, with foundry's spreads and approximation of the normal.
        4 => {
            let three_sigma =
                THREE_SIGMA_MULTIPLIERS[rng.random_range(0..THREE_SIGMA_MULTIPLIERS.len())];
            let normal = (0..8).map(|_| rng.random::<f64>()).sum::<f64>() - 4.0;
            let factor = 1.0 + three_sigma / 3.0 * normal;
            let negative = signed && raw.bit(255);
            let magnitude = if negative { raw.wrapping_neg() } else { raw };
            // The factor in fixed point with 64 fractional bits; `as` clamps a negative one to 0.
            let product: U512 =
                magnitude.widening_mul(U256::from((factor * 2f64.powi(64)) as u128));
            // Saturates at the largest magnitude, as in foundry.
            let scaled = U256::saturating_from(product >> 64).min(top - U256::ONE);
            if negative {
                scaled.wrapping_neg()
            } else {
                scaled
            }
        }
        5 if rng.random() => {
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
        }
        5 => {
            let pow2 = U256::ONE << rng.random_range(1..magnitude_bits);
            let near = [pow2 - U256::ONE, pow2, pow2 + U256::ONE][rng.random_range(0..3)];
            if signed && rng.random() {
                near.wrapping_neg()
            } else {
                near
            }
        }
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

    #[test]
    fn mutations_conform_differ_wrap_and_cross_zero() {
        let mut rng = StdRng::seed_from_u64(0);
        for bits in [8, 24, 256] {
            let uint = |value| DynSolValue::Uint(value, bits);
            let int = |value| DynSolValue::Int(value, bits);
            let (umax, min, max) = (uint_max(bits), int_min(bits), int_max(bits));
            for (start, target) in [
                (uint(U256::ZERO), uint(umax)),
                (uint(umax), uint(U256::ZERO)),
                (int(max), int(min)),
                (int(min), int(max)),
                (int(I256::MINUS_ONE), int(I256::ZERO)),
            ] {
                let ty = start.as_type().unwrap();
                let hits = (0..10_000).filter(|_| {
                    let value = match start {
                        DynSolValue::Uint(value, _) => uint(mutate_uint(value, bits, &mut rng)),
                        DynSolValue::Int(value, _) => int(mutate_int(value, bits, &mut rng)),
                        _ => unreachable!(),
                    };
                    assert!(
                        conforms(&ty, &value) && value != start,
                        "{start:?} -> {value:?}"
                    );
                    value == target
                });
                assert!(hits.count() > 0, "{start:?} never reached {target:?}");
            }
        }
    }
}

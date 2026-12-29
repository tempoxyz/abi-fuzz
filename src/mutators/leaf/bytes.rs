//! `address`, `bytes<N>`, `function`, `bytes` and `string` mutations.

use crate::mutators::havoc;
use alloy_dyn_abi::Word;
use alloy_primitives::{Address, Function, U160};
use rand::{Rng, RngCore, seq::IteratorRandom};
use std::{iter, ops::Range};

/// Characters that commonly break string handling: control, whitespace and
/// escape characters, multi-byte encodings, the replacement character, and
/// invisible, direction-overriding and combining code points.
const SPECIAL_CHARS: [char; 13] = [
    '\0', '\n', '\t', ' ', '"', '\\', '\u{7f}', 'é', '\u{FFFD}', '\u{200B}', '\u{202E}', '\u{301}',
    '😀',
];

/// Returns an address different from `value`.
pub fn mutate_address(value: Address, rng: &mut dyn RngCore) -> Address {
    let mut mutated = match rng.random_range(0..4) {
        // Neighbouring addresses, such as sequentially assigned token addresses.
        0 => {
            let int: U160 = value.into();
            let delta = U160::from(rng.random_range(1u8..=35));
            Address::from(if rng.random() {
                int.wrapping_add(delta)
            } else {
                int.wrapping_sub(delta)
            })
        }
        // Zero, the precompiles at 0x01..=0x0a, and all ones.
        1 => match rng.random_range(0..=11) {
            11 => Address::repeat_byte(0xff),
            low => Address::with_last_byte(low),
        },
        _ => value,
    };
    // Byte-level havoc, also when the boundary drawn is `value` itself.
    if mutated == value {
        mutate_fixed(mutated.as_mut_slice(), rng);
    }
    mutated
}

/// Returns a `bytes<len>` word different from `word`, zero past its first
/// `len` bytes.
///
/// `word` must be zero past its first `len` bytes, and `len` must be in `1..=32`.
pub fn mutate_fixed_bytes(word: Word, len: usize, rng: &mut dyn RngCore) -> Word {
    let mut mutated = word;
    mutate_fixed(&mut mutated[..len], rng);
    mutated
}

/// Returns a `function` (address and selector) different from `value`.
pub fn mutate_function(value: Function, rng: &mut dyn RngCore) -> Function {
    let mut mutated = value;
    mutate_fixed(mutated.as_mut_slice(), rng);
    mutated
}

/// Mutates `bytes` in place, never growing it past `max_len`.
///
/// Returns `false`, leaving `bytes` unchanged, only when no mutation can change
/// it: it is empty and `max_len` is zero.
pub fn mutate_bytes(bytes: &mut Vec<u8>, max_len: usize, rng: &mut dyn RngCore) -> bool {
    let len = bytes.len();
    let room = max_len.saturating_sub(len);
    // Ops 0 and 1 only grow `bytes`, op 2 also needs a byte, and ops 3..7 need
    // a byte and never grow it.
    let ops = match (len, room) {
        (0, 0) => return false,
        (0, _) => 0..2,
        (_, 0) => 3..7,
        _ => 0..7,
    };
    match rng.random_range(ops) {
        0 => {
            let at = rng.random_range(0..=len);
            let count = rng.random_range(1..=room.min(8));
            bytes.splice(at..at, iter::repeat_n(0, count));
            // The insertion changes the length whatever bytes it fills in.
            overwrite(&mut bytes[at..at + count], rng);
        }
        // Zero-pad to the next ABI word boundary.
        1 => bytes.resize((len + 1).next_multiple_of(32).min(max_len), 0),
        // Insert a copy of a range.
        2 => {
            let range = sample_range(len, room, rng);
            let count = range.len();
            let at = rng.random_range(0..=len);
            bytes.extend_from_within(range);
            bytes[at..].rotate_right(count);
        }
        // Havoc within one ABI word.
        3 => {
            let start = 32 * rng.random_range(0..len.div_ceil(32));
            mutate_fixed(&mut bytes[start..len.min(start + 32)], rng);
        }
        4 => {
            bytes.drain(sample_range(len, len, rng));
        }
        5 => {
            let range = &mut bytes[sample_range(len, len, rng)];
            if !overwrite(range, rng) {
                havoc::bit_flip(range, rng);
            }
        }
        _ => bytes.truncate(rng.random_range(0..len)),
    }
    true
}

/// Mutates `value` in place, never growing it past `max_len` bytes of UTF-8.
///
/// Returns `false`, leaving `value` unchanged, only when no mutation can change
/// it: it is empty and `max_len` is zero.
pub fn mutate_string(value: &mut String, max_len: usize, rng: &mut dyn RngCore) -> bool {
    let len = value.len();
    let room = max_len.saturating_sub(len);
    // Op 0 only grows `value`, op 1 also needs a char, and ops 2..5 need a char
    // and never grow it.
    let ops = match (len, room) {
        (0, 0) => return false,
        (0, _) => 0..1,
        (_, 0) => 2..5,
        _ => 0..5,
    };
    let chars = value.chars().count();
    let changed = match rng.random_range(ops) {
        0 => {
            let at = char_start(value, rng.random_range(0..=chars));
            value.insert(at, sample_char(room, rng));
            true
        }
        // Insert a copy of a substring that fits.
        1 => {
            let start = char_start(value, rng.random_range(0..chars));
            let end = value[start..]
                .char_indices()
                .map(|(offset, char)| start + offset + char.len_utf8())
                .take_while(|end| end - start <= room)
                .choose(rng);
            if let Some(end) = end {
                let copy = value[start..end].to_owned();
                value.insert_str(char_start(value, rng.random_range(0..=chars)), &copy);
            }
            end.is_some()
        }
        // Delete a char or a range of chars.
        2 => {
            let max_count = if rng.random() { 1 } else { chars };
            let range = sample_range(chars, max_count, rng);
            let end = char_start(value, range.end);
            value.drain(char_start(value, range.start)..end);
            true
        }
        // Replace a char with one that fits.
        3 => {
            let at = char_start(value, rng.random_range(0..chars));
            let old = value.remove(at);
            let new = sample_char(old.len_utf8().saturating_add(room), rng);
            value.insert(at, new);
            new != old
        }
        _ => {
            value.truncate(char_start(value, rng.random_range(0..chars)));
            true
        }
    };
    // Only ops on a non-empty `value` leave it unchanged.
    if !changed {
        value.remove(char_start(value, rng.random_range(0..chars)));
    }
    true
}

/// Changes `bytes`, which must hold `1..=32` bytes, by one havoc byte op.
fn mutate_fixed(bytes: &mut [u8], rng: &mut dyn RngCore) {
    let original = Word::right_padding_from(bytes);
    let applied = match rng.random_range(0..7) {
        0 => havoc::bit_flip(bytes, rng),
        1 => havoc::interesting_byte(bytes, rng),
        2 => havoc::interesting_word(bytes, rng),
        3 => havoc::interesting_dword(bytes, rng),
        4 => havoc::arith(bytes, rng),
        5 => havoc::boundary(bytes, rng),
        _ => {
            let index = rng.random_range(0..bytes.len());
            havoc::resample(&mut bytes[index..=index], rng)
        }
    };
    if !applied || *bytes == original[..bytes.len()] {
        // A bit flip always changes non-empty `bytes`.
        havoc::bit_flip(bytes, rng);
    }
}

/// Overwrites every byte of `bytes` with `0x00`, `0xff` or a random byte,
/// returning whether any byte changed.
fn overwrite(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    let fill = rng.random_range(0..3);
    let mut changed = false;
    for byte in bytes {
        let new = match fill {
            0 => 0x00,
            1 => 0xff,
            _ => rng.random(),
        };
        changed |= *byte != new;
        *byte = new;
    }
    changed
}

/// A random non-empty range of at most `max_count` indices in `0..len`.
/// Both `len` and `max_count` must be nonzero.
fn sample_range(len: usize, max_count: usize, rng: &mut dyn RngCore) -> Range<usize> {
    let count = rng.random_range(1..=len.min(max_count));
    let start = rng.random_range(0..=len - count);
    start..start + count
}

/// The byte offset of the `index`-th char of `value`, or its length when
/// `index` is its char count.
fn char_start(value: &str, index: usize) -> usize {
    value
        .char_indices()
        .nth(index)
        .map_or(value.len(), |(start, _)| start)
}

/// A [`SPECIAL_CHARS`] entry or a random printable ASCII char, of at most
/// `max_len` UTF-8 bytes. `max_len` must be nonzero.
fn sample_char(max_len: usize, rng: &mut dyn RngCore) -> char {
    let special = SPECIAL_CHARS[rng.random_range(0..SPECIAL_CHARS.len())];
    if rng.random() && special.len_utf8() <= max_len {
        special
    } else {
        char::from(rng.random_range(b' '..=b'~'))
    }
}

#[cfg(test)]
mod tests {
    use super::{mutate_address, mutate_bytes, mutate_fixed_bytes, mutate_function, mutate_string};
    use crate::{conforms, generators::sampler};
    use alloy_dyn_abi::{DynSolType, DynSolValue, Word};
    use alloy_primitives::{Address, Function, U160};
    use rand::{RngCore, SeedableRng, rngs::StdRng};
    use std::fmt::Debug;

    const DRAWS: usize = 2_000;
    const MAX_LENS: [usize; 5] = [0, 1, 7, 32, 96];

    /// Mutates `input` `DRAWS` times under each of `MAX_LENS`, asserting the
    /// return value, that `true` means a change, and that no result grows past
    /// the bound, and returns the results.
    fn mutate_bounded<T: AsRef<[u8]> + Clone + Debug + PartialEq>(
        input: &T,
        mutate: fn(&mut T, usize, &mut dyn RngCore) -> bool,
        rng: &mut StdRng,
    ) -> Vec<T> {
        let len = input.as_ref().len();
        let mut results = Vec::new();
        for max_len in MAX_LENS {
            for _ in 0..DRAWS {
                let mut value = input.clone();
                let changed = mutate(&mut value, max_len, rng);
                assert_eq!(changed, len > 0 || max_len > 0, "{input:?} {max_len}");
                assert_eq!(changed, value != *input, "{input:?} {max_len}");
                assert!(
                    value.as_ref().len() <= max_len.max(len),
                    "{input:?} {max_len}: {value:?}"
                );
                results.push(value);
            }
        }
        results
    }

    #[test]
    fn fixed_size_mutations_change_and_keep_padding() {
        let mut rng = StdRng::seed_from_u64(1);
        for len in 1..=32 {
            let ty = DynSolType::FixedBytes(len);
            for word in [Word::ZERO, sampler::sample_fixed_bytes(len, &mut rng)] {
                for _ in 0..DRAWS {
                    let mutated = mutate_fixed_bytes(word, len, &mut rng);
                    assert_ne!(mutated, word);
                    assert!(
                        conforms(&ty, &DynSolValue::FixedBytes(mutated, len)),
                        "{ty} {mutated}"
                    );
                }
            }
        }
        for value in [Function::ZERO, sampler::sample_function(&mut rng)] {
            for _ in 0..DRAWS {
                assert_ne!(mutate_function(value, &mut rng), value);
            }
        }
    }

    #[test]
    fn address_mutations_change_and_reach_boundaries_and_neighbours() {
        let mut rng = StdRng::seed_from_u64(2);
        // The extremes wrap around, and only 160-bit arithmetic borrows across
        // the five bytes of 2^32 - 1.
        for value in [
            Address::ZERO,
            Address::from(U160::ONE << 32),
            Address::repeat_byte(0xff),
        ] {
            let mutated: Vec<_> = (0..DRAWS)
                .map(|_| mutate_address(value, &mut rng))
                .collect();
            assert!(!mutated.contains(&value), "{value}");
            let int: U160 = value.into();
            for target in [
                Address::ZERO,
                Address::with_last_byte(0x0a),
                Address::from(int.wrapping_add(U160::ONE)),
                Address::from(int.wrapping_sub(U160::ONE)),
            ] {
                assert!(
                    target == value || mutated.contains(&target),
                    "{value} never reached {target}"
                );
            }
        }
    }

    #[test]
    fn bytes_mutations_stay_within_max_len_and_reach_both_ends() {
        let mut rng = StdRng::seed_from_u64(3);
        let grown = mutate_bounded(&Vec::new(), mutate_bytes, &mut rng);
        assert!(grown.contains(&vec![0; 32]), "never padded to a word");
        // Uniform inputs can be overwritten with themselves, and a 32-byte bound
        // leaves too little room to copy all 30 bytes.
        for input in [vec![0], vec![0xff; 30], vec![0x5a; 100]] {
            let results = mutate_bounded(&input, mutate_bytes, &mut rng);
            assert!(results.iter().any(Vec::is_empty), "{input:?}");
        }
    }

    #[test]
    fn string_mutations_stay_within_max_len_and_reach_both_ends() {
        let mut rng = StdRng::seed_from_u64(4);
        let grown = mutate_bounded(&String::new(), mutate_string, &mut rng);
        assert!(
            grown
                .iter()
                .any(|value| value.chars().any(|char| char.len_utf8() == 4))
        );
        // A lone 4-byte char has no copy that fits a 7-byte bound.
        for input in ["a", "😀", "\0é\u{202E}", &"a😀".repeat(20)] {
            let results = mutate_bounded(&input.to_owned(), mutate_string, &mut rng);
            assert!(results.iter().any(String::is_empty), "{input:?}");
        }
    }
}

//! `address`, `bytes<N>`, `function`, `bytes` and `string` mutations.

use super::write_interesting;
use crate::mutators::havoc::{self, ARITH_MAX};
use alloy_dyn_abi::Word;
use alloy_primitives::{Address, Function, U160};
use rand::{Rng, RngCore, seq::IteratorRandom};
use std::{iter, mem, ops::Range};

/// Characters that commonly break string handling.
const SPECIAL_CHARS: &[char] = &[
    '\0', '\n', '\t', ' ', '"', '\\', '\u{7f}', 'é', '\u{FFFD}', '\u{200B}', '\u{202E}', '\u{301}',
    '😀',
];

/// Returns an address different from `value`.
pub fn mutate_address(value: Address, rng: &mut dyn RngCore) -> Address {
    let mut mutated = match rng.random_range(0..4) {
        // Neighbouring addresses, such as sequentially assigned token addresses.
        0 => {
            let int: U160 = value.into();
            let delta = U160::from(rng.random_range(1..=ARITH_MAX));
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
pub fn mutate_fixed_bytes(mut word: Word, len: usize, rng: &mut dyn RngCore) -> Word {
    mutate_fixed(&mut word[..len], rng);
    word
}

/// Returns a `function` (address and selector) different from `value`.
pub fn mutate_function(mut value: Function, rng: &mut dyn RngCore) -> Function {
    mutate_fixed(value.as_mut_slice(), rng);
    value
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
        1 => bytes.resize(
            (len + 1).next_multiple_of(Word::len_bytes()).min(max_len),
            0,
        ),
        // Insert a copy of a range.
        2 => {
            let at = rng.random_range(0..=len);
            bytes.extend_from_within(sample_range(len, room, rng));
            bytes[at..].rotate_left(len - at);
        }
        3 => {
            if let Some(chunk) = bytes.chunks_mut(Word::len_bytes()).choose(rng) {
                mutate_fixed(chunk, rng);
            }
        }
        4 => {
            bytes.drain(sample_range(len, len, rng));
        }
        5 => {
            let chunk = &mut bytes[sample_range(len, len, rng)];
            if !overwrite(chunk, rng) {
                havoc::bit_flip(chunk, rng);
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
                .map(|(offset, c)| start + offset + c.len_utf8())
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
            let range = sample_range(chars, if rng.random() { 1 } else { chars }, rng);
            value.drain(char_start(value, range.start)..char_start(value, range.end));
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
    // Every op applies to non-empty `bytes`, so only an unchanged result needs the fallback.
    match rng.random_range(0..7) {
        // A bit flip, which the fallback below performs.
        0 => {}
        1..=3 => write_interesting(bytes, rng),
        4 => {
            havoc::arith(bytes, rng);
        }
        5 => {
            havoc::boundary(bytes, rng);
        }
        _ => {
            let index = rng.random_range(0..bytes.len());
            havoc::resample(&mut bytes[index..=index], rng);
        }
    }
    if *bytes == original[..bytes.len()] {
        havoc::bit_flip(bytes, rng);
    }
}

/// Fills `bytes` with all `0x00`, all `0xff` or random bytes, returning
/// whether any byte changed.
fn overwrite(bytes: &mut [u8], rng: &mut dyn RngCore) -> bool {
    let fill = [Some(0x00), Some(0xff), None][rng.random_range(0..3)];
    let mut changed = false;
    for byte in bytes {
        let new = fill.unwrap_or_else(|| rng.random());
        changed |= mem::replace(byte, new) != new;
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
    use rand::{Rng, RngCore, SeedableRng, rngs::StdRng};
    use std::fmt::Debug;

    const DRAWS: usize = 2_000;

    #[test]
    fn fixed_size_mutations_change_and_keep_padding() {
        let mut rng = StdRng::seed_from_u64(0);
        for _ in 0..10 * DRAWS {
            let len = rng.random_range(1..=32);
            let word = if rng.random() {
                Word::ZERO
            } else {
                sampler::sample_fixed_bytes(len, &mut rng)
            };
            let mutated = mutate_fixed_bytes(word, len, &mut rng);
            let ty = DynSolType::FixedBytes(len);
            assert!(mutated != word && conforms(&ty, &DynSolValue::FixedBytes(mutated, len)));
            let address = sampler::sample_address(&mut rng);
            assert_ne!(mutate_address(address, &mut rng), address);
            let function = sampler::sample_function(&mut rng);
            assert_ne!(mutate_function(function, &mut rng), function);
        }
    }

    fn bounded<T: AsRef<[u8]> + Clone + Debug + PartialEq>(
        inputs: [T; 3],
        mutate: fn(&mut T, usize, &mut dyn RngCore) -> bool,
    ) -> (bool, bool) {
        let mut rng = StdRng::seed_from_u64(1);
        let (mut emptied, mut grew) = (false, false);
        for input in inputs {
            let len = input.as_ref().len();
            for max_len in [0, 1, 7, 96] {
                for _ in 0..DRAWS {
                    let mut value = input.clone();
                    let changed = mutate(&mut value, max_len, &mut rng);
                    let new_len = value.as_ref().len();
                    assert_eq!(changed, len > 0 || max_len > 0, "{input:?} {max_len}");
                    assert_eq!(changed, value != input, "{input:?} {max_len}");
                    assert!(
                        new_len <= max_len.max(len),
                        "{input:?} {max_len}: {value:?}"
                    );
                    emptied |= len > 0 && new_len == 0;
                    grew |= new_len > len;
                }
            }
        }
        (emptied, grew)
    }

    #[test]
    fn bytes_and_strings_stay_within_max_len_and_reach_both_ends() {
        let bytes = [vec![], vec![0x5a; 5], vec![0x5a; 100]];
        assert_eq!(bounded(bytes, mutate_bytes), (true, true));
        let strings = [String::new(), "é😀".to_owned(), "a😀".repeat(20)];
        assert_eq!(bounded(strings, mutate_string), (true, true));
    }
}

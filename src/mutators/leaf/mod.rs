//! Mutations of single ABI values that keep them valid for their type.
//!
//! Every function returns or writes a value that still
//! [`conform`](crate::conforms)s to the type of its input.

use crate::mutators::havoc;
use rand::{Rng, RngCore};

mod bytes;
mod number;

pub use bytes::{mutate_address, mutate_bytes, mutate_fixed_bytes, mutate_function, mutate_string};
pub use number::{mutate_int, mutate_uint};

/// Overwrites a random window of the non-empty `bytes` with an interesting 1, 2
/// or 4-byte big-endian value that fits.
fn write_interesting(bytes: &mut [u8], rng: &mut dyn RngCore) {
    let fits = match rng.random_range(0..=bytes.len().ilog2().min(2)) {
        0 => havoc::interesting_byte(bytes, rng),
        1 => havoc::interesting_word(bytes, rng),
        _ => havoc::interesting_dword(bytes, rng),
    };
    debug_assert!(fits);
}

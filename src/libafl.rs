//! LibAFL interop adapters.
//!
//! Bridges between abi-fuzz primitives (which are written against
//! [`rand::RngCore`]) and LibAFL's own [`libafl_bolts::rands::Rand`]
//! trait. Enabled by the `libafl` cargo feature.
//!
//! Why this lives here, not in each downstream fuzzer: every LibAFL
//! consumer of abi-fuzz needs the same RngCore↔Rand wrapper. Owning
//! it once removes the awkward ad-hoc dance where each call site
//! either hand-rolls a wrapper or wraps in two directions
//! (`LibaflRng → ... → ToLibafl → ...`) when an abi-fuzz callback
//! needs to call back into a LibAFL-shaped API.
//!
//! ```no_run
//! # #[cfg(feature = "libafl")]
//! # {
//! use abi_fuzz::libafl::LibaflRng;
//! use abi_fuzz::{Generator, generators::RandomGenerator};
//! use alloy_json_abi::Function;
//!
//! let mut rand = libafl_bolts::rands::StdRand::with_seed(42);
//! let mut rng = LibaflRng::new(&mut rand);
//! let func = Function::parse("transfer(address,uint256)").unwrap();
//! let _calldata = RandomGenerator::default().generate_calldata(&func, &mut rng);
//! # }
//! ```

use libafl_bolts::rands::Rand;
use rand::RngCore;

/// Wraps any [`Rand`] so it satisfies [`RngCore`]. Construct once at
/// the boundary between LibAFL and abi-fuzz; pass `&mut LibaflRng` to
/// every abi-fuzz API that wants `&mut dyn RngCore`.
///
/// Holds a `&mut R` so the underlying RNG's stream stays in sync with
/// surrounding LibAFL state (don't clone — let the wrapper move
/// ownership of the borrow for as long as the abi-fuzz call lasts).
pub struct LibaflRng<'a, R: Rand + ?Sized> {
    inner: &'a mut R,
}

impl<'a, R: Rand + ?Sized> LibaflRng<'a, R> {
    /// Wrap a borrowed [`Rand`] for the duration of one abi-fuzz call.
    pub fn new(inner: &'a mut R) -> Self {
        Self { inner }
    }
}

impl<R: Rand + ?Sized> RngCore for LibaflRng<'_, R> {
    fn next_u32(&mut self) -> u32 {
        self.inner.next() as u32
    }

    fn next_u64(&mut self) -> u64 {
        self.inner.next()
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        for chunk in dst.chunks_mut(8) {
            let bytes = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libafl_bolts::rands::StdRand;
    use rand::Rng;

    #[test]
    fn libafl_rng_drives_rand_apis() {
        let mut rand = StdRand::with_seed(0xdeadbeef);
        let mut rng = LibaflRng::new(&mut rand);
        // Just ensure the rand crate's ergonomic helpers compile and
        // don't panic against the wrapper.
        let _ = rng.random_range(0..32u32);
        let mut buf = [0u8; 16];
        rng.fill_bytes(&mut buf);
    }
}

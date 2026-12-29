//! # abi-fuzz
//!
//! Minimal, composable fuzzing primitives for Solidity ABIs.
//!
//! Core building blocks:
//!
//! - [`Generator`] — produce a fresh [`DynSolValue`] for a [`DynSolType`].
//! - [`Mutator`] — perturb an existing [`DynSolValue`] in place.
//! - [`Dictionary`] — typed value oracle consulted by both.
//! - [`Catalog`] — look up functions and generate arguments from pre-parsed types.
//! - [`Runner`] — thin RNG holder used by foundry-style fuzz workers.
//!
//! Built-in implementations live in [`generators`] and [`mutators`]; pick one
//! out of the box or bring your own:
//!
//! - [`generators`] — `RandomGenerator`, `EchidnaGenerator`, plus
//!   [`generators::sampler`] leaf samplers and [`generators::IntDistribution`]
//!   / [`generators::UintDistribution`] strategies.
//! - [`mutators`] — `RecursiveMutator`, `SpliceMutator`, `ScheduledMutator`,
//!   plus [`mutators::havoc`] byte-level perturbations and [`mutators::seq`]
//!   sequence-level operations. Pair [`mutators::seq::ListEdit`] with
//!   [`mutators::IdRemap`] to repair references during replay.
//! - [`shrink`] — deterministic deletion candidates and causal slicing for minimizing failing sequences.
//!
//! ```
//! use abi_fuzz::{Generator, generators::RandomGenerator};
//! use alloy_json_abi::Function;
//!
//! let func = Function::parse("transfer(address,uint256)").unwrap();
//! let mut rng = abi_fuzz::Runner::random();
//! let calldata = RandomGenerator::default().generate_calldata(&func, &mut rng);
//! ```

#![warn(missing_docs, unreachable_pub)]

use alloy_dyn_abi::{DynSolType, DynSolValue, JsonAbiExt};
use alloy_json_abi::Function;
use alloy_primitives::{Address, Bytes, I256, U256};
use rand::{RngCore, SeedableRng};
use rand_chacha::ChaCha12Rng;

mod catalog;
pub mod dict;
pub mod generators;
pub mod mutators;
pub mod shrink;
mod width;

pub use catalog::{Call, Catalog};
pub use dict::{Dictionary, LayeredDict, Snapshot, TokenSet};

/// Returns whether `value` is a valid ABI value of type `ty`.
///
/// The shapes must match as for [`DynSolType::matches`], and in addition every
/// `uint<N>` and `int<N>` must fit in `N` bits and every `bytes<N>` must be zero
/// past its first `N` bytes. Like `matches`, struct and field names are not
/// compared, and a struct value conforms to a tuple type of the same fields.
pub fn conforms(ty: &DynSolType, value: &DynSolValue) -> bool {
    match (ty, value) {
        (DynSolType::Uint(bits), DynSolValue::Uint(value, size)) => {
            size == bits && value.bit_len() <= *bits
        }
        (DynSolType::Int(bits), DynSolValue::Int(value, size)) => {
            size == bits && width::int_width(*value) <= *bits
        }
        (DynSolType::FixedBytes(len), DynSolValue::FixedBytes(word, size)) => {
            size == len
                && word
                    .get(*len..)
                    .is_some_and(|padding| padding.iter().all(|&byte| byte == 0))
        }
        (DynSolType::Array(elem), DynSolValue::Array(values)) => {
            values.iter().all(|value| conforms(elem, value))
        }
        (DynSolType::FixedArray(elem, len), DynSolValue::FixedArray(values)) => {
            values.len() == *len && values.iter().all(|value| conforms(elem, value))
        }
        (
            DynSolType::Tuple(types) | DynSolType::CustomStruct { tuple: types, .. },
            DynSolValue::Tuple(values) | DynSolValue::CustomStruct { tuple: values, .. },
        ) => {
            types.len() == values.len()
                && types
                    .iter()
                    .zip(values)
                    .all(|(ty, value)| conforms(ty, value))
        }
        _ => ty.matches(value),
    }
}

/// Compile integration snippets against the public API.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
#[doc = include_str!("../docs/SEQUENCES.md")]
struct IntegrationDoctests;

/// Produces fresh [`DynSolValue`]s from a [`DynSolType`].
///
/// Implementors decide *how* to sample (uniform, biased, dictionary-driven). The
/// trait makes no assumption other than the produced value is type-compatible.
///
/// A custom generator can specialize a top-level type and delegate the rest.
/// Here, addresses nested inside tuples or arrays use the inner generator.
///
/// ```rust
/// use abi_fuzz::{Generator, generators::RandomGenerator};
/// use alloy_dyn_abi::{DynSolType, DynSolValue};
/// use alloy_primitives::Address;
/// use rand::{RngCore, seq::IndexedRandom};
///
/// struct MyGen {
///     known: Vec<Address>,
///     inner: RandomGenerator,
/// }
///
/// impl Generator for MyGen {
///     fn generate(&mut self, ty: &DynSolType, rng: &mut dyn RngCore) -> DynSolValue {
///         if matches!(ty, DynSolType::Address) && let Some(&address) = self.known.choose(rng) {
///             return DynSolValue::Address(address);
///         }
///         self.inner.generate(ty, rng)
///     }
/// }
/// ```
pub trait Generator {
    /// Generate one value of the given type.
    fn generate(&mut self, ty: &DynSolType, rng: &mut dyn RngCore) -> DynSolValue;

    /// Generate one value of the given type while respecting caller-provided constraints.
    ///
    /// Implementations that do not understand constraints may ignore them. The default
    /// implementation preserves source compatibility by delegating to [`Generator::generate`].
    fn generate_constrained(
        &mut self,
        ty: &DynSolType,
        constraints: Option<&Constraints>,
        rng: &mut dyn RngCore,
    ) -> DynSolValue {
        let _ = constraints;
        self.generate(ty, rng)
    }

    /// Generate one value per input parameter of `func`.
    fn generate_args(&mut self, func: &Function, rng: &mut dyn RngCore) -> Vec<DynSolValue> {
        func.inputs
            .iter()
            .map(|p| {
                self.generate(
                    &p.selector_type().parse().expect("valid selector type"),
                    rng,
                )
            })
            .collect()
    }

    /// ABI-encode generated arguments as calldata (selector + args) for `func`.
    fn generate_calldata(&mut self, func: &Function, rng: &mut dyn RngCore) -> Bytes {
        func.abi_encode_input(&self.generate_args(func, rng))
            .expect("type-driven generation always encodes")
            .into()
    }
}

/// Mutates an existing [`DynSolValue`] in place.
///
/// A mutator leaves the value untouched and returns `false` when no applicable
/// mutation exists, so a composer can fall back to another mutator.
///
/// A custom mutator can specialize some types and defer the rest. As the hook of
/// a [`mutators::RecursiveMutator`], it is tried at every node the mutation
/// visits, so here addresses nested inside tuples or arrays also come from `known`.
///
/// ```rust
/// use abi_fuzz::{Mutator, generators::RandomGenerator, mutators::RecursiveMutator};
/// use alloy_dyn_abi::{DynSolType, DynSolValue};
/// use alloy_primitives::Address;
/// use rand::{RngCore, seq::IndexedRandom};
///
/// struct KnownAddresses {
///     known: Vec<Address>,
/// }
///
/// impl Mutator for KnownAddresses {
///     fn mutate(&mut self, _: &DynSolType, value: &mut DynSolValue, rng: &mut dyn RngCore) -> bool {
///         if let DynSolValue::Address(address) = value && let Some(&known) = self.known.choose(rng) {
///             *address = known;
///             return true;
///         }
///         false
///     }
/// }
///
/// let hook = KnownAddresses { known: vec![Address::repeat_byte(1)] };
/// let mut mutator = RecursiveMutator::new(RandomGenerator::default(), hook);
/// let ty: DynSolType = "(bool,address)[]".parse().unwrap();
/// let mut value = DynSolValue::Array(vec![DynSolValue::Tuple(vec![
///     false.into(),
///     Address::ZERO.into(),
/// ])]);
/// mutator.mutate(&ty, &mut value, &mut abi_fuzz::Runner::seeded([7; 32]));
/// ```
pub trait Mutator {
    /// Mutates `value`, which must [`conform`](conforms) to `ty`, in place so that it
    /// still conforms.
    ///
    /// Returns `false` if `value` was left untouched, or `true` if a new value was
    /// written (which may equal the old one).
    fn mutate(&mut self, ty: &DynSolType, value: &mut DynSolValue, rng: &mut dyn RngCore) -> bool;
}

/// Bias to apply inside a constrained range.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Weighted {
    /// Sample anywhere in the range.
    #[default]
    None,
    /// Prefer the lower third of the range.
    Min,
    /// Prefer the upper third of the range.
    Max,
}

/// Caller-supplied bounds for constrained ABI generation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Constraints {
    /// Inclusive minimum value for numeric generation.
    pub min: Option<DynSolValue>,
    /// Inclusive maximum value for numeric generation.
    pub max: Option<DynSolValue>,
    /// Numeric range bias.
    pub weighted: Weighted,
    /// Maximum generated length for variable-sized values.
    pub max_len: Option<usize>,
    /// Values that must not be generated.
    pub excluded: Vec<DynSolValue>,
}

impl Constraints {
    /// Create unconstrained generation bounds.
    pub fn none() -> Self {
        Self::default()
    }

    /// Create unsigned integer bounds.
    pub fn uint(min: Option<U256>, max: Option<U256>) -> Self {
        Self {
            min: min.map(|value| DynSolValue::Uint(value, 256)),
            max: max.map(|value| DynSolValue::Uint(value, 256)),
            ..Self::default()
        }
    }

    /// Create unsigned integer bounds with only an inclusive maximum.
    pub fn uint_max(max: U256) -> Self {
        Self::uint(None, Some(max))
    }

    /// Create signed integer bounds.
    pub fn int(min: Option<I256>, max: Option<I256>) -> Self {
        Self {
            min: min.map(|value| DynSolValue::Int(value, 256)),
            max: max.map(|value| DynSolValue::Int(value, 256)),
            ..Self::default()
        }
    }

    /// Create variable-size bounds.
    pub fn max_len(max_len: usize) -> Self {
        Self {
            max_len: Some(max_len),
            ..Self::default()
        }
    }

    /// Create address constraints that exclude the provided addresses.
    pub fn address_excluding(excluded: impl IntoIterator<Item = Address>) -> Self {
        Self {
            excluded: excluded.into_iter().map(DynSolValue::Address).collect(),
            ..Self::default()
        }
    }

    /// Returns whether `value` satisfies these constraints.
    pub fn satisfied_by(&self, value: &DynSolValue) -> bool {
        if self.excluded.iter().any(|excluded| excluded == value) {
            return false;
        }

        if let Some(max_len) = self.max_len {
            match value {
                DynSolValue::Bytes(bytes) if bytes.len() > max_len => return false,
                DynSolValue::String(string) if string.chars().count() > max_len => return false,
                DynSolValue::Array(values) if values.len() > max_len => return false,
                _ => {}
            }
        }

        if let Some((value, _)) = value.as_uint() {
            if let Some((min, _)) = self.min.as_ref().and_then(DynSolValue::as_uint)
                && value < min
            {
                return false;
            }
            if let Some((max, _)) = self.max.as_ref().and_then(DynSolValue::as_uint)
                && value > max
            {
                return false;
            }
        }

        if let Some((value, _)) = value.as_int() {
            if let Some((min, _)) = self.min.as_ref().and_then(DynSolValue::as_int)
                && value < min
            {
                return false;
            }
            if let Some((max, _)) = self.max.as_ref().and_then(DynSolValue::as_int)
                && value > max
            {
                return false;
            }
        }

        true
    }
}

/// Generates arbitrary host-side values.
///
/// This is the non-ABI sibling of [`Generator`]: callers can use it for values
/// such as transaction envelopes.
pub trait ValueGenerator<T> {
    /// Generate a fresh value.
    fn generate_value(&mut self, rng: &mut dyn RngCore) -> T;
}

impl<T, F> ValueGenerator<T> for F
where
    F: FnMut(&mut dyn RngCore) -> T,
{
    fn generate_value(&mut self, rng: &mut dyn RngCore) -> T {
        self(rng)
    }
}

/// Zero-sized [`Dictionary`] that always returns `None`. The default `D` for
/// [`generators::RandomGenerator`] when no dictionary is attached.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDict;

impl Dictionary for NoDict {
    fn sample(&self, _ty: &DynSolType, _rng: &mut dyn RngCore) -> Option<DynSolValue> {
        None
    }
}

/// Lightweight fuzz runner: a thin RNG holder.
///
/// Construct via [`Runner::random`] for a non-deterministic seed,
/// [`Runner::seeded`] for a 32-byte ChaCha12 seed (matching foundry's
/// existing per-worker seeding), or [`Runner::with_rng`] to plug in a
/// custom RNG.
///
/// Implements [`RngCore`] by forwarding to the inner RNG, so the
/// [`rand::Rng`] ergonomic helpers (`random_range`, etc.) work directly.
#[derive(Clone)]
pub struct Runner<R: RngCore = ChaCha12Rng> {
    rng: R,
}

impl Runner<ChaCha12Rng> {
    /// Construct with a fresh OS-seeded ChaCha12 RNG.
    pub fn random() -> Self {
        Self::with_rng(ChaCha12Rng::from_os_rng())
    }

    /// Construct with a deterministic ChaCha12 RNG seeded from the given
    /// 32-byte buffer.
    pub fn seeded(seed: [u8; 32]) -> Self {
        Self::with_rng(ChaCha12Rng::from_seed(seed))
    }
}

impl<R: RngCore> Runner<R> {
    /// Construct with the given RNG.
    pub fn with_rng(rng: R) -> Self {
        Self { rng }
    }

    /// Borrow the inner RNG.
    pub fn rng(&mut self) -> &mut R {
        &mut self.rng
    }
}

impl<R: RngCore> RngCore for Runner<R> {
    fn next_u32(&mut self) -> u32 {
        self.rng.next_u32()
    }
    fn next_u64(&mut self) -> u64 {
        self.rng.next_u64()
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        self.rng.fill_bytes(dest)
    }
}

impl<R: RngCore + std::fmt::Debug> std::fmt::Debug for Runner<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner").finish_non_exhaustive()
    }
}

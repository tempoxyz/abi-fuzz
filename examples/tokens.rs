//! LibAFL-style typed `Tokens` dictionary for `abi-fuzz`.
//!
//! Demonstrates four downstream pieces the core library deliberately leaves
//! out:
//!
//! 1. [`Tokens`] — LibAFL `Tokens` analog, a typed in-memory token map.
//! 2. [`TokensDict`] — adapter that turns any [`Tokens`] into an
//!    [`abi_fuzz::Dictionary`] for [`RandomGenerator`] / [`SpliceMutator`].
//! 3. [`TokenReplace`] / [`TokenInsert`] — leaf-replace and array/bytes
//!    insert mutators backed by the same dictionary (LibAFL "extras" stage).
//! 4. [`NeighborhoodExpander`] — Echidna `enhanceConstants` decorator that
//!    expands every numeric token to `n ± k` (`k = 1..=3`) at every uint/int
//!    width and every bytes/string token to its zero-padded `bytesN`
//!    variants.
//!
//! Run: `cargo run --example tokens`.

use abi_fuzz::{
    Dictionary, Generator, Mutator,
    generators::RandomGenerator,
    mutators::{ScheduledMutator, SpliceMutator},
};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::{Address, B256, I256, U256};
use rand::{Rng, RngCore, SeedableRng};
use rand_chacha::ChaCha12Rng;
use std::{collections::HashMap, sync::Arc};

// ---------------------------------------------------------------------------
// 1. Tokens — typed in-memory dictionary
// ---------------------------------------------------------------------------

/// LibAFL-style typed token container.
///
/// Implementors hand out values matching a [`DynSolType`]. Distinct from the
/// core [`Dictionary`] trait: a `Tokens` impl owns the storage and exposes
/// bulk insert/iteration; a `Dictionary` is the read-only oracle the
/// generator/mutator consults.
pub trait Tokens: Send + Sync {
    /// Sample a uniformly random token of the given type, or `None` if the
    /// container has no token for `ty`.
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue>;
}

/// `HashMap<DynSolType, Vec<DynSolValue>>`-backed [`Tokens`].
///
/// Mirrors LibAFL's `Tokens`: every key holds an ordered, deduplicated set of
/// values. Insertion preserves insertion order so callers can favour earlier
/// entries deterministically when needed.
#[derive(Debug, Default, Clone)]
pub struct InMemoryTokens {
    by_type: HashMap<DynSolType, Vec<DynSolValue>>,
}

impl InMemoryTokens {
    /// Empty container.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a token. No-op if the value's runtime type does not match `ty`
    /// or if the same value is already present.
    pub fn insert(&mut self, ty: DynSolType, value: DynSolValue) {
        if !value.matches(&ty) {
            return;
        }
        let bucket = self.by_type.entry(ty).or_default();
        if !bucket.iter().any(|v| v == &value) {
            bucket.push(value);
        }
    }

    /// Total token count across all types.
    pub fn len(&self) -> usize {
        self.by_type.values().map(Vec::len).sum()
    }

    /// True iff no tokens are stored.
    pub fn is_empty(&self) -> bool {
        self.by_type.values().all(Vec::is_empty)
    }

    /// Iterate `(type, value)` pairs in insertion order per type.
    pub fn iter(&self) -> impl Iterator<Item = (&DynSolType, &DynSolValue)> {
        self.by_type
            .iter()
            .flat_map(|(ty, vs)| vs.iter().map(move |v| (ty, v)))
    }
}

impl Tokens for InMemoryTokens {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        let bucket = self.by_type.get(ty)?;
        if bucket.is_empty() {
            return None;
        }
        Some(bucket[rng.random_range(0..bucket.len())].clone())
    }
}

// ---------------------------------------------------------------------------
// 2. Tokens → Dictionary adapter
// ---------------------------------------------------------------------------

/// Adapter exposing any [`Tokens`] as an [`abi_fuzz::Dictionary`].
///
/// Used to plug a token container into [`RandomGenerator::with_dict`] (leaf
/// bias) and [`SpliceMutator::new`] (subtree splice).
pub struct TokensDict<T: Tokens>(pub T);

impl<T: Tokens> Dictionary for TokensDict<T> {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        self.0.sample(ty, rng)
    }
}

// ---------------------------------------------------------------------------
// 3a. TokenReplace — pick a leaf node, swap with a same-typed token
// ---------------------------------------------------------------------------

/// Replace a uniformly random *leaf* node in the input value with a same-typed
/// token from the dictionary.
///
/// Differs from [`SpliceMutator`] in two ways:
/// * Only **leaves** are eligible (not inner tuple/array/struct nodes), so
///   the replacement is always a verbatim token rather than a synthesized
///   subtree.
/// * Returns the input unchanged when the dictionary has nothing for the
///   chosen leaf's type.
pub struct TokenReplace<D: Dictionary> {
    dict: D,
}

impl<D: Dictionary> TokenReplace<D> {
    /// Build a `TokenReplace` mutator backed by `dict`.
    pub fn new(dict: D) -> Self {
        Self { dict }
    }
}

impl<D: Dictionary> Mutator for TokenReplace<D> {
    fn mutate(
        &mut self,
        _ty: &DynSolType,
        value: DynSolValue,
        rng: &mut dyn RngCore,
    ) -> DynSolValue {
        let mut leaves = Vec::new();
        collect_leaf_paths(&value, &mut Vec::new(), &mut leaves);
        if leaves.is_empty() {
            return value;
        }
        let path = &leaves[rng.random_range(0..leaves.len())];
        let leaf_ty = leaf_type_at(&value, path).expect("leaf path resolves");
        let Some(replacement) = self.dict.sample(&leaf_ty, rng) else {
            return value;
        };
        replace_at(value, path, replacement)
    }
}

// ---------------------------------------------------------------------------
// 3b. TokenInsert — pick a list-shaped node, insert a same-typed token element
// ---------------------------------------------------------------------------

/// Insert a token element into a uniformly random `Array` / `FixedArray` /
/// `Bytes` / `String` node in the input value.
///
/// * For `Array`, the inserted value matches the array's inner type.
/// * For `FixedArray`, the size grows by one (consumers that need fixed
///   length must reject — keeps mutator dumb on purpose).
/// * For `Bytes` / `String`, a `bytes1` or single-char token is required;
///   when none is available we fall back to a random byte.
pub struct TokenInsert<D: Dictionary> {
    dict: D,
}

impl<D: Dictionary> TokenInsert<D> {
    /// Build a `TokenInsert` mutator backed by `dict`.
    pub fn new(dict: D) -> Self {
        Self { dict }
    }
}

impl<D: Dictionary> Mutator for TokenInsert<D> {
    fn mutate(
        &mut self,
        _ty: &DynSolType,
        value: DynSolValue,
        rng: &mut dyn RngCore,
    ) -> DynSolValue {
        let mut sites = Vec::new();
        collect_insertable_paths(&value, &mut Vec::new(), &mut sites);
        if sites.is_empty() {
            return value;
        }
        let path = sites[rng.random_range(0..sites.len())].clone();
        insert_at(value, &path, &self.dict, rng)
    }
}

// ---------------------------------------------------------------------------
// 4. NeighborhoodExpander — Echidna `enhanceConstants`
// ---------------------------------------------------------------------------

/// Decorator that wraps a base [`Tokens`] with Echidna-style constant
/// expansion:
///
/// * Every harvested `uint*`/`int*` `n` is also offered as `n ± k` for
///   `k ∈ 1..=3`, replicated at every standard width (8, 16, 32, 64, 128,
///   256), saturating on overflow.
/// * Every harvested `bytes`/`string` is also offered as zero-padded
///   `bytesN` for `N ∈ {1, 2, 4, 8, 16, 20, 32}` whenever its length fits.
///
/// Generation is **lazy**: nothing is materialized up-front. On a
/// `sample(ty, rng)` call we either delegate to the base for an exact-type
/// hit or compose a value on demand from the base's neighborhood.
pub struct NeighborhoodExpander<T: Tokens> {
    base: T,
}

impl<T: Tokens> NeighborhoodExpander<T> {
    /// Wrap `base` with neighborhood expansion.
    pub fn new(base: T) -> Self {
        Self { base }
    }

    fn expand_uint(&self, bits: usize, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        // Consult the base for any uint of any standard width and rebucket.
        let seed = self.any_uint(rng)?;
        let delta = rng.random_range(0..=3u8);
        let signed_delta = if rng.random::<bool>() {
            delta as i32
        } else {
            -(delta as i32)
        };
        let candidate = if signed_delta >= 0 {
            seed.saturating_add(U256::from(signed_delta as u64))
        } else {
            seed.saturating_sub(U256::from((-signed_delta) as u64))
        };
        let mask = if bits == 256 {
            U256::MAX
        } else {
            (U256::ONE << bits) - U256::ONE
        };
        Some(DynSolValue::Uint(candidate & mask, bits))
    }

    fn expand_int(&self, bits: usize, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        let seed = self.any_int(rng)?;
        let delta = I256::try_from(rng.random_range(0..=3i64) as i64).ok()?;
        let candidate = if rng.random::<bool>() {
            seed.saturating_add(delta)
        } else {
            seed.saturating_sub(delta)
        };
        Some(DynSolValue::Int(candidate, bits))
    }

    fn expand_fixed_bytes(&self, n: usize, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        // Look for a `bytes`/`string` token and zero-pad on the right to width
        // `n`. Truncates if the seed is longer than `n`.
        let seed = self.any_bytes(rng)?;
        let mut buf = [0u8; 32];
        let copy_len = seed.len().min(n);
        buf[..copy_len].copy_from_slice(&seed[..copy_len]);
        Some(DynSolValue::FixedBytes(B256::from(buf), n))
    }

    fn any_uint(&self, rng: &mut dyn RngCore) -> Option<U256> {
        for bits in [256usize, 128, 64, 32, 16, 8] {
            if let Some(DynSolValue::Uint(v, _)) = self.base.sample(&DynSolType::Uint(bits), rng) {
                return Some(v);
            }
        }
        None
    }

    fn any_int(&self, rng: &mut dyn RngCore) -> Option<I256> {
        for bits in [256usize, 128, 64, 32, 16, 8] {
            if let Some(DynSolValue::Int(v, _)) = self.base.sample(&DynSolType::Int(bits), rng) {
                return Some(v);
            }
        }
        None
    }

    fn any_bytes(&self, rng: &mut dyn RngCore) -> Option<Vec<u8>> {
        if let Some(DynSolValue::Bytes(b)) = self.base.sample(&DynSolType::Bytes, rng) {
            return Some(b);
        }
        if let Some(DynSolValue::String(s)) = self.base.sample(&DynSolType::String, rng) {
            return Some(s.into_bytes());
        }
        None
    }
}

impl<T: Tokens> Tokens for NeighborhoodExpander<T> {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        // 1. Exact-type hit on the base wins (cheapest, deterministic).
        if let Some(hit) = self.base.sample(ty, rng) {
            return Some(hit);
        }
        // 2. Expand from a related seed.
        match ty {
            DynSolType::Uint(bits) => self.expand_uint(*bits, rng),
            DynSolType::Int(bits) => self.expand_int(*bits, rng),
            DynSolType::FixedBytes(n) => self.expand_fixed_bytes(*n, rng),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// internal helpers — leaf / insertable site enumeration & in-place edits
// ---------------------------------------------------------------------------

/// Path into a `DynSolValue`: each element is the index into the parent's
/// child list (`Tuple`/`Array`/`FixedArray`/`CustomStruct`).
type Path = Vec<usize>;

fn is_leaf(v: &DynSolValue) -> bool {
    !matches!(
        v,
        DynSolValue::Tuple(_)
            | DynSolValue::Array(_)
            | DynSolValue::FixedArray(_)
            | DynSolValue::CustomStruct { .. }
    )
}

fn children(v: &DynSolValue) -> Option<&[DynSolValue]> {
    match v {
        DynSolValue::Tuple(c) | DynSolValue::Array(c) | DynSolValue::FixedArray(c) => Some(c),
        DynSolValue::CustomStruct { tuple, .. } => Some(tuple),
        _ => None,
    }
}

fn collect_leaf_paths(v: &DynSolValue, here: &mut Path, out: &mut Vec<Path>) {
    if is_leaf(v) {
        out.push(here.clone());
        return;
    }
    if let Some(cs) = children(v) {
        for (i, child) in cs.iter().enumerate() {
            here.push(i);
            collect_leaf_paths(child, here, out);
            here.pop();
        }
    }
}

fn collect_insertable_paths(v: &DynSolValue, here: &mut Path, out: &mut Vec<Path>) {
    match v {
        DynSolValue::Array(_)
        | DynSolValue::FixedArray(_)
        | DynSolValue::Bytes(_)
        | DynSolValue::String(_) => out.push(here.clone()),
        _ => {}
    }
    if let Some(cs) = children(v) {
        for (i, child) in cs.iter().enumerate() {
            here.push(i);
            collect_insertable_paths(child, here, out);
            here.pop();
        }
    }
}

fn leaf_type_at(v: &DynSolValue, path: &[usize]) -> Option<DynSolType> {
    let mut cur = v;
    for &i in path {
        cur = children(cur)?.get(i)?;
    }
    cur.as_type()
}

fn replace_at(v: DynSolValue, path: &[usize], replacement: DynSolValue) -> DynSolValue {
    if path.is_empty() {
        return replacement;
    }
    let (idx, rest) = (path[0], &path[1..]);
    match v {
        DynSolValue::Tuple(mut cs) => {
            if let Some(slot) = cs.get_mut(idx) {
                let taken = std::mem::replace(slot, DynSolValue::Bool(false));
                *slot = replace_at(taken, rest, replacement);
            }
            DynSolValue::Tuple(cs)
        }
        DynSolValue::Array(mut cs) => {
            if let Some(slot) = cs.get_mut(idx) {
                let taken = std::mem::replace(slot, DynSolValue::Bool(false));
                *slot = replace_at(taken, rest, replacement);
            }
            DynSolValue::Array(cs)
        }
        DynSolValue::FixedArray(mut cs) => {
            if let Some(slot) = cs.get_mut(idx) {
                let taken = std::mem::replace(slot, DynSolValue::Bool(false));
                *slot = replace_at(taken, rest, replacement);
            }
            DynSolValue::FixedArray(cs)
        }
        DynSolValue::CustomStruct {
            name,
            prop_names,
            mut tuple,
        } => {
            if let Some(slot) = tuple.get_mut(idx) {
                let taken = std::mem::replace(slot, DynSolValue::Bool(false));
                *slot = replace_at(taken, rest, replacement);
            }
            DynSolValue::CustomStruct {
                name,
                prop_names,
                tuple,
            }
        }
        other => other,
    }
}

fn insert_at<D: Dictionary>(
    v: DynSolValue,
    path: &[usize],
    dict: &D,
    rng: &mut dyn RngCore,
) -> DynSolValue {
    if path.is_empty() {
        return insert_into_node(v, dict, rng);
    }
    let (idx, rest) = (path[0], &path[1..]);
    match v {
        DynSolValue::Tuple(mut cs) => {
            if let Some(slot) = cs.get_mut(idx) {
                let taken = std::mem::replace(slot, DynSolValue::Bool(false));
                *slot = insert_at(taken, rest, dict, rng);
            }
            DynSolValue::Tuple(cs)
        }
        DynSolValue::Array(mut cs) => {
            if let Some(slot) = cs.get_mut(idx) {
                let taken = std::mem::replace(slot, DynSolValue::Bool(false));
                *slot = insert_at(taken, rest, dict, rng);
            }
            DynSolValue::Array(cs)
        }
        DynSolValue::FixedArray(mut cs) => {
            if let Some(slot) = cs.get_mut(idx) {
                let taken = std::mem::replace(slot, DynSolValue::Bool(false));
                *slot = insert_at(taken, rest, dict, rng);
            }
            DynSolValue::FixedArray(cs)
        }
        DynSolValue::CustomStruct {
            name,
            prop_names,
            mut tuple,
        } => {
            if let Some(slot) = tuple.get_mut(idx) {
                let taken = std::mem::replace(slot, DynSolValue::Bool(false));
                *slot = insert_at(taken, rest, dict, rng);
            }
            DynSolValue::CustomStruct {
                name,
                prop_names,
                tuple,
            }
        }
        other => other,
    }
}

fn insert_into_node<D: Dictionary>(v: DynSolValue, dict: &D, rng: &mut dyn RngCore) -> DynSolValue {
    match v {
        DynSolValue::Array(mut cs) => {
            let elem_ty = cs
                .first()
                .and_then(|c| c.as_type())
                .unwrap_or(DynSolType::Uint(256));
            let elem = dict
                .sample(&elem_ty, rng)
                .unwrap_or(DynSolValue::Uint(U256::ZERO, 256));
            let pos = if cs.is_empty() {
                0
            } else {
                rng.random_range(0..=cs.len())
            };
            cs.insert(pos, elem);
            DynSolValue::Array(cs)
        }
        DynSolValue::FixedArray(mut cs) => {
            // Caller-beware: this grows beyond the declared size. See type docs.
            let elem_ty = cs
                .first()
                .and_then(|c| c.as_type())
                .unwrap_or(DynSolType::Uint(256));
            let elem = dict
                .sample(&elem_ty, rng)
                .unwrap_or(DynSolValue::Uint(U256::ZERO, 256));
            let pos = if cs.is_empty() {
                0
            } else {
                rng.random_range(0..=cs.len())
            };
            cs.insert(pos, elem);
            DynSolValue::FixedArray(cs)
        }
        DynSolValue::Bytes(mut bs) => {
            let byte = dict
                .sample(&DynSolType::FixedBytes(1), rng)
                .and_then(|v| match v {
                    DynSolValue::FixedBytes(w, _) => Some(w[0]),
                    _ => None,
                })
                .unwrap_or_else(|| (rng.next_u32() & 0xff) as u8);
            let pos = if bs.is_empty() {
                0
            } else {
                rng.random_range(0..=bs.len())
            };
            bs.insert(pos, byte);
            DynSolValue::Bytes(bs)
        }
        DynSolValue::String(mut s) => {
            // ASCII-only insertion to keep round-trips deterministic.
            let byte = dict
                .sample(&DynSolType::FixedBytes(1), rng)
                .and_then(|v| match v {
                    DynSolValue::FixedBytes(w, _) => Some(w[0]),
                    _ => None,
                })
                .map(|b| if b.is_ascii() { b as char } else { 'a' })
                .unwrap_or((b'a' + (rng.next_u32() & 0x1f) as u8) as char);
            let bytes = s.as_bytes();
            let pos = if bytes.is_empty() {
                0
            } else {
                rng.random_range(0..=bytes.len())
            };
            s.insert(pos, byte);
            DynSolValue::String(s)
        }
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Demo
// ---------------------------------------------------------------------------

fn main() {
    // 1. Build a token dictionary with a couple of "interesting" leaves.
    let mut tokens = InMemoryTokens::new();
    tokens.insert(
        DynSolType::Uint(256),
        DynSolValue::Uint(U256::from(1_000u64), 256),
    );
    tokens.insert(DynSolType::Uint(256), DynSolValue::Uint(U256::MAX, 256));
    tokens.insert(
        DynSolType::Address,
        DynSolValue::Address(Address::repeat_byte(0xde)),
    );
    tokens.insert(DynSolType::Bytes, DynSolValue::Bytes(b"deadbeef".to_vec()));
    tokens.insert(DynSolType::String, DynSolValue::String("ERC20".to_string()));
    println!("base tokens: {}", tokens.len());

    // 2. Wrap with Echidna-style neighborhood expansion.
    let expanded = NeighborhoodExpander::new(tokens);
    let mut rng = ChaCha12Rng::from_seed([7u8; 32]);
    for _ in 0..3 {
        let v = expanded.sample(&DynSolType::Uint(64), &mut rng);
        println!("expanded uint64 sample: {v:?}");
    }
    for _ in 0..3 {
        let v = expanded.sample(&DynSolType::FixedBytes(20), &mut rng);
        println!("expanded bytes20 sample: {v:?}");
    }

    // 3. Plug into a generator (leaf bias) and a splice mutator (subtree).
    //    `Arc<dyn Dictionary>` lets us share the same dict across the
    //    generator and every mutator without lifetime gymnastics.
    let dict: Arc<dyn Dictionary> = Arc::new(TokensDict(expanded));
    let mut gen_ = RandomGenerator {
        dict: dict.clone(),
        dict_bias: 60,
        ..default_random()
    };
    let ty: DynSolType = "(uint256,address,bytes)".parse().unwrap();
    let initial = gen_.generate(&ty, &mut rng);
    println!("\ndict-biased generator initial: {initial:?}");

    // 4. Compose TokenReplace + TokenInsert + SpliceMutator under
    //    ScheduledMutator (each applied with weight 1).
    let mut scheduler = ScheduledMutator {
        stages: vec![
            Box::new(TokenReplace::new(dict.clone())),
            Box::new(TokenInsert::new(dict.clone())),
            Box::new(SpliceMutator::new(dict.clone())),
        ],
        rounds: 1..=3,
    };

    let mut current = initial;
    for step in 0..5 {
        current = scheduler.mutate(&ty, current, &mut rng);
        println!("step {step}: {current:?}");
    }
}

/// Helper to build a default `RandomGenerator` with type-erased dictionary
/// slot — `RandomGenerator::default()` is `RandomGenerator<NoDict>` so we can't
/// reuse it directly when we want to swap `dict` for `Arc<dyn Dictionary>`.
fn default_random() -> RandomGenerator<Arc<dyn Dictionary>> {
    let stub: Arc<dyn Dictionary> = Arc::new(abi_fuzz::NoDict);
    let d = RandomGenerator::<abi_fuzz::NoDict>::default();
    RandomGenerator {
        max_array_len: d.max_array_len,
        max_bytes_len: d.max_bytes_len,
        int: d.int,
        uint: d.uint,
        dict: stub,
        dict_bias: 0,
    }
}

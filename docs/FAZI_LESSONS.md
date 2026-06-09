# Lessons from `0xalpharush/fazi` for `abi-fuzz`

A focused review of [`fazi`](https://github.com/0xalpharush/fazi) — a libFuzzer
reimplementation in Rust — and what we can borrow for `abi-fuzz`.

`fazi` is a *full engine* (corpus + scheduler + coverage + mutator) where
`abi-fuzz` is deliberately just typed generators/mutators. Most of fazi's value
for us sits at the **engine boundary above** our [`Generator`](../src/lib.rs#L53)/[`Mutator`](../src/lib.rs#L82)
traits: scheduling, dictionary promotion, sequence-length growth, and the
pull-shaped FFI design. A few low-cost tactics also fit cleanly *inside*
[`RandomGenerator`](../src/generators/mod.rs#L45).

This document is the sibling of [`LAIN_LESSONS.md`](../docs/LAIN_LESSONS.md):
where lain taught us about *structural* concerns (constraints, fixups, field
budgets, reseed determinism), fazi teaches us about *engine* concerns
(scheduling, coverage-driven dictionary growth, replay) and confirms our
*passive* trait shape was the right call.

---

## TL;DR — three takeaways

| # | Lesson | Effort | Where it lands |
|---|---|---|---|
| 1 | **Coverage-driven dictionary promotion** across our static / persistent / local tiers | ~120 LoC | abi-fuzz core (`dict::Tiered`) + foundry plumbing |
| 2 | **Pull-API builder** so foundry just owns a typed generator, feeds the local dict per-iteration, and asks for `generate`/`mutate` | ~60 LoC | abi-fuzz core (`generators::RandomGeneratorBuilder`) |
| 3 | **Engine-side tactics**: BinaryHeap+tournament scheduler, log-budget per seed, gradual call-sequence growth, backtrace-hash crash dedup, codec fallback chain | ~150 LoC | foundry `WorkerCorpus`, not abi-fuzz core |

Items 1 and 2 are tightly coupled — the builder is what gives foundry a clean
seam to wire the three dict tiers through. Item 3 is everything else worth
mentioning; it lives downstream.

Two things in fazi we should **not** copy: see [§ Anti-patterns](#what-fazi-does-that-we-should-not-copy).

---

## 1. Two-tier becomes three-tier dictionary promotion

### What fazi does

Fazi runs two tables side by side:

- A **volatile** `COMPARISON_OPERANDS` map populated by
  `__sanitizer_cov_trace_cmp[1248]` and `memcmp` hooks during every iteration.
  Drained after each run.
- A **persistent session** `Dictionary` of `(offset, value)` pairs that fed an
  `UseCmpValue` mutation **and the resulting input gained new coverage**.

The promotion rule is the whole point: a CMP operand is interesting in
*principle* (the program clearly cared about that constant), but it's only
worth keeping if some mutation actually *used it productively*. Without the
filter the persistent table fills up with millions of one-shot operands and
becomes useless noise.

### How that maps to abi-fuzz's three tiers

We already have a 3-tier story implicit in our codebase but no policy
connecting them:

| Tier | Lifetime | Source | Today |
|---|---|---|---|
| **Static** | program-lifetime, read-only | hardcoded boundary tables (`u256::MAX`, `0`, sign-bit, `2^k`, common addresses) | `mutators::havoc::interesting_*_constants()` in [havoc.rs](../src/mutators/havoc.rs) — not exposed as a `Dictionary` |
| **Persistent** | per-campaign (one fuzz run / one foundry invocation) | source-AST literals harvested from Solidity, plus *promoted* runtime values | foundry's `LiteralsDictionary` exists but is not wired through `Dictionary` |
| **Local** | per-iteration / per-call-sequence | runtime CMP operands, storage writes, return data, push bytes observed during execution | foundry's `EvmFuzzState`/`FuzzDictionary` exists, also not wired |

What's missing is **the link between Local and Persistent**: a way for the
host (foundry) to say *"this local value was actually used by a mutator and
the resulting test increased coverage — promote it"*.

### Proposed API: `Tiered` + promotion callback

The full set of types — meant to drop into [`src/dict.rs`](../src/dict.rs) more or
less as-is. None of this touches the existing `Dictionary` / `TokenSet` /
`LayeredDict` definitions; it's all additive.

```rust
// abi-fuzz core: dict.rs additions

use std::cell::RefCell;
use alloy_dyn_abi::{DynSolType, DynSolValue};
use rand::{Rng, RngCore};

/// Read-write extension of [`Dictionary`].
///
/// Sample-only sites keep using `Dictionary`. Hosts that *grow* a dictionary
/// (foundry's per-worker persistent + local stores) require `DictionaryMut`.
///
/// `TokenSet` gets a blanket impl below; users with their own dict types
/// implement these two methods.
pub trait DictionaryMut: Dictionary {
    /// Insert one typed value. Implementations may evict on capacity.
    fn insert(&mut self, ty: DynSolType, value: DynSolValue);

    /// Remove every entry. Used by the local tier between iterations.
    fn clear(&mut self);
}

impl DictionaryMut for TokenSet {
    fn insert(&mut self, ty: DynSolType, value: DynSolValue) {
        TokenSet::insert(self, ty, value);
    }
    fn clear(&mut self) {
        // No existing `clear` on TokenSet; trivially adding one:
        self.buckets.clear();
        self.drop_cursor.clear();
    }
}

/// Tier selector used inside `Tiered::sample`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier { Static, Persistent, Local }

/// Per-tier sampling weights (out of any positive total).
///
/// Defaults to `10 / 30 / 60` — prefer freshly-observed values, fall back
/// to harvested literals, fall back to compile-time boundaries. This mirrors
/// fazi's implicit ordering (CMP operands first, dictionary second).
#[derive(Clone, Copy, Debug)]
pub struct TierWeights {
    pub static_: u8,
    pub persistent: u8,
    pub local: u8,
}

impl Default for TierWeights {
    fn default() -> Self { Self { static_: 10, persistent: 30, local: 60 } }
}

/// Three-tier dictionary with weighted sampling and explicit promotion.
///
/// - `static_`    : read-only, program-lifetime boundary tables. Never grows.
///                  Typically `StaticTokens::default()` (wraps
///                  `mutators::havoc::interesting_*_constants()` as typed
///                  values for `Uint(8..=256)` / `Int(8..=256)`).
/// - `persistent` : campaign-lifetime. Pre-loaded with source-AST literals.
///                  Grows **only** via [`Tiered::promote_used`] when the host
///                  signals new coverage.
/// - `local`      : per-iteration. Cleared at [`Tiered::reset_local`].
///                  Receives every runtime-observed value via
///                  [`Tiered::feed_local`].
///
/// `used_from_local` records every value that the active iteration sampled
/// out of the local tier. On a coverage win the host calls `promote_used()`
/// and those entries move to `persistent`. Without a win the trace is
/// discarded by the next `reset_local()` — exactly the filter that keeps
/// the persistent tier from drowning under noise.
///
/// `RefCell` (not `Mutex`) because a `RandomGenerator<D>` is owned by one
/// fuzz worker. Cross-worker shared dicts are expected to be wrapped in
/// `Arc<...>` at the outer layer (matches the existing `Dictionary` impls
/// at [dict.rs:197](../src/dict.rs#L197)).
#[derive(Debug)]
pub struct Tiered<S: Dictionary, P: DictionaryMut, L: DictionaryMut> {
    pub static_: S,
    pub persistent: P,
    pub local: L,
    pub weights: TierWeights,
    used_from_local: RefCell<Vec<(DynSolType, DynSolValue)>>,
}

impl<S: Dictionary, P: DictionaryMut, L: DictionaryMut> Tiered<S, P, L> {
    pub fn new(static_: S, persistent: P, local: L, weights: TierWeights) -> Self {
        Self {
            static_, persistent, local, weights,
            used_from_local: RefCell::new(Vec::new()),
        }
    }

    /// Clear the per-iteration local tier and the used-from-local trace.
    /// Call at the start of every fuzz iteration.
    pub fn reset_local(&mut self) {
        self.local.clear();
        self.used_from_local.get_mut().clear();
    }

    /// Append a runtime-observed value to the local tier. The host (foundry
    /// inspector) calls this for every EVM event of interest:
    /// CMP operands, SSTORE/SLOAD words, RETURNDATA chunks, PUSH bytes.
    pub fn feed_local(&mut self, ty: DynSolType, value: DynSolValue) {
        self.local.insert(ty, value);
    }

    /// Promote every local value the active iteration actually sampled into
    /// `persistent`. Call only after observing new coverage; otherwise the
    /// trace is discarded by the next `reset_local`.
    pub fn promote_used(&mut self) {
        for (ty, v) in self.used_from_local.get_mut().drain(..) {
            self.persistent.insert(ty, v);
        }
    }

    /// Number of values pending promotion (for diagnostics / metrics).
    pub fn used_count(&self) -> usize {
        self.used_from_local.borrow().len()
    }
}

impl<S, P, L> Dictionary for Tiered<S, P, L>
where S: Dictionary, P: DictionaryMut, L: DictionaryMut
{
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        // Iterate the three tiers in a random order weighted by `weights`,
        // first hit wins (LayeredDict semantics). Tiers with weight 0 are
        // skipped entirely.
        for tier in weighted_order(self.weights, rng) {
            let hit = match tier {
                Tier::Static     => self.static_.sample(ty, rng),
                Tier::Persistent => self.persistent.sample(ty, rng),
                Tier::Local      => {
                    let v = self.local.sample(ty, rng)?;
                    self.used_from_local.borrow_mut().push((ty.clone(), v.clone()));
                    Some(v)
                }
            };
            if let Some(v) = hit { return Some(v); }
        }
        None
    }
}

/// Yield the three tiers in a random order weighted by `w`, skipping any
/// tier whose weight is 0. Returns at most 3 entries.
fn weighted_order(w: TierWeights, rng: &mut dyn RngCore) -> Vec<Tier> {
    let mut pool: Vec<(Tier, u32)> = [
        (Tier::Static,     w.static_   as u32),
        (Tier::Persistent, w.persistent as u32),
        (Tier::Local,      w.local      as u32),
    ].into_iter().filter(|(_, n)| *n > 0).collect();

    let mut order = Vec::with_capacity(pool.len());
    while !pool.is_empty() {
        let total: u32 = pool.iter().map(|(_, n)| n).sum();
        let mut draw = rng.random_range(0..total);
        let idx = pool.iter().position(|(_, n)| {
            if draw < *n { true } else { draw -= n; false }
        }).unwrap();
        order.push(pool.swap_remove(idx).0);
    }
    order
}
```

The companion `StaticTokens` wraps the boundary tables we already maintain
in [`src/mutators/havoc.rs`](../src/mutators/havoc.rs#L131) into a typed dictionary, so the static tier is
non-empty out of the box:

```rust
// abi-fuzz core: dict.rs additions (or a new dict/static.rs)

use crate::mutators::havoc::{
    INTERESTING_8, INTERESTING_16, INTERESTING_32, INTERESTING_64,
    INTERESTING_128, interesting_256_constants,
};
use alloy_primitives::{I256, U256};

/// Read-only `Dictionary` backed by `mutators::havoc` boundary tables.
///
/// Buckets:
/// - `Uint(8/16/32/64/128/256)` and `Int(8/16/32/64/128/256)` — boundary
///   values cast / sign-extended into the requested width.
/// - `Address`, `Bool`, `FixedBytes(N)`, `Bytes`, `String` — left to the
///   caller's persistent tier; static doesn't try to guess.
#[derive(Debug, Default, Clone, Copy)]
pub struct StaticTokens;

impl Dictionary for StaticTokens {
    fn sample(&self, ty: &DynSolType, rng: &mut dyn RngCore) -> Option<DynSolValue> {
        match ty {
            DynSolType::Uint(bits) => {
                let v = pick_uint(*bits, rng)?;
                Some(DynSolValue::Uint(v, *bits))
            }
            DynSolType::Int(bits) => {
                let v = pick_int(*bits, rng)?;
                Some(DynSolValue::Int(v, *bits))
            }
            _ => None,
        }
    }
}

fn pick_uint(bits: usize, rng: &mut dyn RngCore) -> Option<U256> {
    // For `bits <= 128` pick from the matching INTERESTING_N table and mask;
    // for 256 pick from `interesting_256_constants()` directly.
    if bits == 256 {
        let table = interesting_256_constants();
        let pick = table.choose(rng)?;
        return Some(U256::from_be_bytes(*pick));
    }
    let mask = (U256::from(1u8) << bits) - U256::from(1u8);
    let raw: i128 = match bits {
        n if n <= 8   => *INTERESTING_8 .choose(rng)? as i128,
        n if n <= 16  => *INTERESTING_16.choose(rng)? as i128,
        n if n <= 32  => *INTERESTING_32.choose(rng)? as i128,
        n if n <= 64  => *INTERESTING_64.choose(rng)? as i128,
        _             => *INTERESTING_128.choose(rng)?,
    };
    let unsigned = U256::from(raw as u128); // 2's complement wrap is intended
    Some(unsigned & mask)
}

fn pick_int(bits: usize, rng: &mut dyn RngCore) -> Option<I256> {
    // Symmetric to pick_uint, but interpret table entries as signed and
    // sign-extend through I256.
    /* ... ~15 lines, omitted for brevity ... */
    None
}
```

### Per-tier policies

| Tier | Bucket capacity | Eviction | Insertion |
|---|---|---|---|
| Static | unbounded (small in practice) | none | constructor only |
| Persistent | cap per `(bucket, width)` — e.g. 256 entries | round-robin (existing `TokenSet` policy at [dict.rs:118](../src/dict.rs#L118)) | source-AST literals at start + `promote_used()` calls |
| Local | small cap (e.g. 64) | round-robin | `feed_local()` per EVM step |

The promotion rule keeps Persistent from drowning: an EVM with 10k SLOADs per
test would otherwise saturate it in seconds. Promotion only fires when a
sampled value contributed to a coverage-positive input — same signal-to-noise
filter fazi uses.

### Why not fold static and persistent together?

Two reasons:

1. **Static is type-driven, persistent is value-driven.** Static gives you
   `u256::MAX` for *any* `Uint(256)` request without ever observing the
   program. Persistent gives you the literal `1e18` because the contract
   wrote `1 ether` somewhere. Different signals, different lifetimes, worth
   separate weights.
2. **Static is shareable across workers without locking.** Persistent and
   local are per-worker mutable. Keeping the boundary tables in a separate
   `Arc<StaticTokens>` lets us hand the same `Arc` to every fuzz worker for
   free.

### Cost

- abi-fuzz core: `Tiered<S, P, L>`, `TierWeights`, `DictionaryMut`,
  `weighted_order` helper, default `StaticTokens` wrapping
  `interesting_*_constants()`. ~120 LoC.
- foundry: 1 inspector callback into `feed_local`, 1 coverage-event callback
  into `promote_used`/`reset_local`. ~30 LoC of glue.

---

## 2. Pull-API design with `RandomGenerator::builder()`

### What fazi does

Fazi exposes `fazi_start_iteration(&data, &len)` and
`fazi_end_iteration(need_more_data)` instead of a single `LLVMFuzzerTestOneInput`
callback. The host controls its own event loop:

```diagram
╭─────────────────────────────────────────────────╮
│  Host loop (e.g. foundry invariant runner)      │
│                                                 │
│  builder = RandomGenerator::builder()           │
│      .static_dict(...)                          │
│      .persistent_dict(...)                      │
│      .dict_weights(...)                         │
│      .uint(UintDistribution::Mixed(...))        │
│      .max_array_len(16)                         │
│      .build();                                  │
│                                                 │
│  for iter in 0.. {                              │
│      gen.reset_local();        ── pull #1       │
│      value = gen.generate(&ty, &mut rng); ── #2 │
│      // run EVM, harvest values                 │
│      gen.feed_local(ty, observed);              │
│      // ...                                     │
│      if coverage_grew { gen.promote_used(); }   │
│  }                                              │
╰─────────────────────────────────────────────────╯
```

This is *exactly* what we want for foundry. Foundry already owns the call
sequence, the EVM, and the coverage signal. It doesn't need a fuzzer engine
on top — it needs a typed generator with a clean per-iteration handshake.

### What changes in abi-fuzz

We're 80% there: `Generator::generate(ty, rng)` is passive, `Runner` is just
an RNG holder, `RandomGenerator<D>` already owns a dictionary. The missing
pieces are:

1. **A builder** for ergonomic construction with weights and tier dicts. The
   existing `RandomGenerator<D>` struct has 6 public fields — direct
   construction works but is awkward when most fields take defaults.
2. **`reset_local`/`feed_local`/`promote_used`** forwarded from the generator
   to its dict (only meaningful when `D = Tiered<...>`).

Both pieces are additive: today's `RandomGenerator::default()` keeps working
unchanged.

#### Builder sketch

A typed builder paired with a `RandomGenerator::builder()` entry point. The
`dict<D2>()` method changes the type parameter, so a chain like
`.dict(tiered).dict_bias(40).build()` is fully type-inferred. Defaults match
the current `RandomGenerator::default()` at [generators/mod.rs:62](../src/generators/mod.rs#L62) so a
`builder().build()` call is observationally identical to `default()`.

```rust
// abi-fuzz core: generators/mod.rs additions

use crate::{Dictionary, NoDict};
use crate::generators::{IntDistribution, UintDistribution};

/// Builder for [`RandomGenerator<D>`].
///
/// All setters are owned `self -> Self`; chaining `.dict(...)` swaps the
/// type parameter from `NoDict` to whatever you hand it.
#[derive(Debug, Clone)]
pub struct RandomGeneratorBuilder<D: Dictionary = NoDict> {
    max_array_len: usize,
    max_bytes_len: usize,
    int: IntDistribution,
    uint: UintDistribution,
    dict: D,
    dict_bias: u8,
}

impl RandomGeneratorBuilder<NoDict> {
    /// Defaults match `RandomGenerator::default()`.
    pub fn new() -> Self {
        Self {
            max_array_len: 32,
            max_bytes_len: 32,
            int:  IntDistribution::Uniform,
            uint: UintDistribution::Uniform,
            dict: NoDict,
            dict_bias: 0,
        }
    }
}

impl Default for RandomGeneratorBuilder<NoDict> {
    fn default() -> Self { Self::new() }
}

impl<D: Dictionary> RandomGeneratorBuilder<D> {
    pub fn max_array_len(mut self, n: usize) -> Self { self.max_array_len = n; self }
    pub fn max_bytes_len(mut self, n: usize) -> Self { self.max_bytes_len = n; self }
    pub fn int (mut self, d: IntDistribution)  -> Self { self.int  = d; self }
    pub fn uint(mut self, d: UintDistribution) -> Self { self.uint = d; self }

    /// Probability (0..=100) of consulting the dictionary before random
    /// sampling. Clamped to `100`.
    pub fn dict_bias(mut self, bias: u8) -> Self {
        self.dict_bias = bias.min(100);
        self
    }

    /// Replace the dictionary, changing the type parameter.
    ///
    /// Convenience for the most common chain: pass a `Tiered<...>` or a
    /// custom impl without restating every prior setter.
    pub fn dict<D2: Dictionary>(self, dict: D2) -> RandomGeneratorBuilder<D2> {
        RandomGeneratorBuilder {
            max_array_len: self.max_array_len,
            max_bytes_len: self.max_bytes_len,
            int:  self.int,
            uint: self.uint,
            dict,
            dict_bias: self.dict_bias,
        }
    }

    pub fn build(self) -> RandomGenerator<D> {
        RandomGenerator {
            max_array_len: self.max_array_len,
            max_bytes_len: self.max_bytes_len,
            int:  self.int,
            uint: self.uint,
            dict: self.dict,
            dict_bias: self.dict_bias,
        }
    }
}

impl RandomGenerator<NoDict> {
    /// Entry point for fluent construction.
    pub fn builder() -> RandomGeneratorBuilder<NoDict> {
        RandomGeneratorBuilder::new()
    }
}
```

#### Per-iteration handshake (only meaningful for `Tiered`)

The handshake (`reset_local` / `feed_local` / `promote_used`) lives on the
`Tiered` struct itself — host code that knows it built a `Tiered` calls them
directly. To keep the door open for other promotion-aware dicts without
forcing every caller to name the concrete `Tiered<S, P, L>` instantiation,
expose a thin trait and a no-op blanket:

```rust
// abi-fuzz core: dict.rs additions

/// Per-iteration handshake for dictionaries that track promotion state.
///
/// Default impl: all three methods are no-ops. `Tiered<S, P, L>` overrides
/// them (its methods just forward to the trait methods). `NoDict`,
/// `TokenSet`, and `LayeredDict` get the no-op behaviour for free.
pub trait IterableDict: Dictionary {
    fn reset_local(&mut self) {}
    fn feed_local(&mut self, _ty: DynSolType, _value: DynSolValue) {}
    fn promote_used(&mut self) {}
}

// Blanket no-op so every existing Dictionary impl satisfies IterableDict.
// `default impl` keeps Tiered's concrete impl as the override.
impl<D: Dictionary + ?Sized> IterableDict for D {}

impl<S, P, L> IterableDict for Tiered<S, P, L>
where S: Dictionary, P: DictionaryMut, L: DictionaryMut
{
    fn reset_local(&mut self)   { Tiered::reset_local(self) }
    fn feed_local(&mut self, ty: DynSolType, v: DynSolValue) {
        Tiered::feed_local(self, ty, v)
    }
    fn promote_used(&mut self)  { Tiered::promote_used(self) }
}
```

> The blanket `impl<D: Dictionary + ?Sized> IterableDict for D {}` plus a
> concrete override for `Tiered` requires either `min_specialization` (nightly)
> or a marker-pattern workaround. A backward-compatible alternative is to
> drop the blanket and require callers to opt in via `impl IterableDict for
> MyDict {}` — one-line boilerplate per dict, no nightly. Pick whichever
> matches our MSRV policy; see the `specialization` discussion in
> [docs/PRIMITIVES.md](../docs/PRIMITIVES.md).

Then `RandomGenerator<D>` forwards the three methods only when
`D: IterableDict`:

```rust
// abi-fuzz core: generators/mod.rs additions

impl<D: IterableDict> RandomGenerator<D> {
    /// Start a new fuzz iteration: clear the local tier (if any).
    pub fn reset_local(&mut self) { self.dict.reset_local() }

    /// Feed a runtime-observed value into the local tier (if any).
    pub fn feed_local(&mut self, ty: DynSolType, v: DynSolValue) {
        self.dict.feed_local(ty, v)
    }

    /// Promote local hits used by this iteration into the persistent tier.
    /// No-op for dicts that don't track promotion.
    pub fn promote_used(&mut self) { self.dict.promote_used() }
}
```

For `D = NoDict`, `TokenSet`, `LayeredDict`, etc., all three methods compile
to no-ops — zero overhead, zero behaviour change.

### What this gives foundry

A self-contained per-worker setup with no engine running on top. Below is
the full sketch — construction, the inspector that feeds the local tier,
and the per-iteration loop.

#### One-time per-worker setup

```rust
// foundry side: e.g. crates/evm/evm/src/executors/fuzz/setup.rs

use abi_fuzz::{
    Runner, Generator,
    dict::{StaticTokens, Tiered, TierWeights, TokenSet},
    generators::{RandomGenerator, UintDistribution, IntDistribution},
};
use alloy_dyn_abi::{DynSolType, DynSolValue};

/// Per-worker fuzz state. One of these per parallel fuzz worker; no `Arc`,
/// no `Mutex` — the dict tiers live inline.
pub struct FuzzWorker {
    pub runner: Runner,                                  // ChaCha12 RNG
    pub gen:    RandomGenerator<Tiered<StaticTokens, TokenSet, TokenSet>>,
}

impl FuzzWorker {
    pub fn new(
        seed: [u8; 32],
        harvested_literals: impl IntoIterator<Item = (DynSolType, DynSolValue)>,
    ) -> Self {
        // Tier 1 — static: boundary tables compiled in.
        let static_dict = StaticTokens::default();

        // Tier 2 — persistent: source-AST literals at start; grows via
        // `promote_used`. Cap each bucket at 256 entries (round-robin
        // eviction, see TokenSet::insert at dict.rs:118).
        let persistent  = TokenSet::from_pairs(harvested_literals)
            .with_capacity(Some(256));

        // Tier 3 — local: cleared every iteration. Cap kept small so
        // unsampled junk doesn't accumulate within a single sequence.
        let local       = TokenSet::default().with_capacity(Some(64));

        let tiered = Tiered::new(
            static_dict, persistent, local,
            TierWeights::default(),               // 10 / 30 / 60
        );

        let gen = RandomGenerator::builder()
            .max_array_len(16)
            .max_bytes_len(64)
            .uint(UintDistribution::Mixed(/* existing foundry UintGenerator */))
            .int (IntDistribution::Mixed(/*  existing foundry IntGenerator  */))
            .dict_bias(40)                        // 40% dict / 60% random
            .dict(tiered)
            .build();

        Self { runner: Runner::seeded(seed), gen }
    }
}
```

#### The inspector — one method to call per EVM event

`feed_local` is the only entry point. The inspector typed-classifies each
raw word it sees and hands it over. No new traits to implement on the
foundry side; the dict tier's typing matches `DynSolType` directly.

```rust
// foundry side: crates/evm/evm/src/inspectors/abi_fuzz_dict.rs

use revm::{Inspector, EvmContext, interpreter::{Interpreter, OpCode, InterpreterAction}};
use abi_fuzz::dict::Tiered;
use alloy_primitives::{U256, Address, B256};
use alloy_dyn_abi::{DynSolType, DynSolValue};

pub struct DictFeederInspector<'a, S, P, L>
where S: abi_fuzz::Dictionary,
      P: abi_fuzz::dict::DictionaryMut,
      L: abi_fuzz::dict::DictionaryMut,
{
    pub tiered: &'a mut Tiered<S, P, L>,
}

impl<S, P, L, DB> Inspector<DB> for DictFeederInspector<'_, S, P, L>
where S: abi_fuzz::Dictionary,
      P: abi_fuzz::dict::DictionaryMut,
      L: abi_fuzz::dict::DictionaryMut,
{
    fn step(&mut self, interp: &mut Interpreter, _ctx: &mut EvmContext<DB>) {
        // CMP operands — exactly fazi's signal. Every EQ/LT/GT/SLT/SGT
        // captures the top two stack words as Uint256 candidates.
        match interp.current_opcode() {
            OpCode::EQ | OpCode::LT | OpCode::GT | OpCode::SLT | OpCode::SGT => {
                let stack = interp.stack().data();
                if stack.len() >= 2 {
                    let a = stack[stack.len() - 1];
                    let b = stack[stack.len() - 2];
                    self.feed_word(a);
                    self.feed_word(b);
                }
            }
            OpCode::SSTORE => {
                let stack = interp.stack().data();
                if stack.len() >= 2 {
                    let v = stack[stack.len() - 2]; // value (top is key)
                    self.feed_word(v);
                }
            }
            // PUSH bytes are already harvested at deploy time into
            // `persistent` via foundry's existing literal collector; no
            // need to re-feed at runtime.
            _ => {}
        }
    }

    fn call_end(&mut self, _ctx: &mut EvmContext<DB>, _: &CallInputs, outcome: CallOutcome)
        -> CallOutcome
    {
        // RETURNDATA chunks: split into 32-byte words, feed each as Uint256.
        for chunk in outcome.result.output.chunks_exact(32) {
            let word = U256::from_be_slice(chunk);
            self.feed_word(word);
        }
        outcome
    }
}

impl<S, P, L> DictFeederInspector<'_, S, P, L>
where S: abi_fuzz::Dictionary,
      P: abi_fuzz::dict::DictionaryMut,
      L: abi_fuzz::dict::DictionaryMut,
{
    fn feed_word(&mut self, w: U256) {
        // One word, three plausible typed views — let the dict bucket them.
        // Sampling later picks the matching bucket for whatever DynSolType
        // is being generated, so multi-view insertion is cheap insurance.
        self.tiered.feed_local(DynSolType::Uint(256), DynSolValue::Uint(w, 256));

        // Low 160 bits as an address.
        let addr = Address::from_word(B256::from(w));
        self.tiered.feed_local(DynSolType::Address, DynSolValue::Address(addr));

        // As bytes32 (zero-cost: same backing storage).
        self.tiered.feed_local(
            DynSolType::FixedBytes(32),
            DynSolValue::FixedBytes(B256::from(w), 32),
        );
    }
}
```

#### The per-iteration loop

```rust
// foundry side: per-fuzz-call inside the existing fuzz runner

for iter in 0..fuzz_runs {
    // 1. Reset the local tier and the used-trace.
    worker.gen.reset_local();

    // 2. Generate calldata for the target function.
    let calldata = worker.gen.generate_calldata(&function, &mut worker.runner);

    // 3. Build an executor wrapped with our inspector.
    let mut inspector = DictFeederInspector {
        tiered: worker.gen.dict_mut(),  // 1-line accessor; see below
    };
    let outcome = evm.transact_with_inspector(calldata, &mut inspector)?;

    // 4. Coverage event? Promote the local entries this iteration sampled.
    //    (foundry already computes `new_coverage` for corpus scheduling.)
    if outcome.new_coverage {
        worker.gen.promote_used();
    }

    // 5. Standard foundry assertions / counterexample handling.
    if outcome.reverted {
        record_failure(calldata, outcome);
    }
}
```

The `dict_mut()` accessor is a one-liner addition to `RandomGenerator<D>`:

```rust
// abi-fuzz core: generators/mod.rs
impl<D: Dictionary> RandomGenerator<D> {
    /// Mutable access to the underlying dictionary. Required for inspector
    /// callbacks that grow the local tier.
    pub fn dict_mut(&mut self) -> &mut D { &mut self.dict }
}
```

#### Why this shape

- **No `Generator` callback inversion**: the generator is a passive object;
  foundry calls into it.
- **No opaque engine state**: zero global statics (fazi has many —
  `COVERAGE`, `TESTCASE_COVERAGE`, `LAST_INPUT`, ...). Every per-worker
  field lives inline in `FuzzWorker`.
- **One feed path, three bucket views**: a single 32-byte word is filed as
  `Uint(256)`, `Address`, and `FixedBytes(32)` simultaneously. The
  `Tiered::sample` consumer pulls only the bucket matching its requested
  `DynSolType`, so the multi-view insertion is *strictly additive* — no
  wrong-type values can leak.
- **Promotion is one call**: `gen.promote_used()` after the existing
  `new_coverage` decision. Foundry already tracks coverage; we're just
  hooking the bucket-graduation step onto that event.
- **No new threads, no new channels**: the inspector borrows `&mut Tiered`
  for the duration of the call. The borrow ends when the call ends; no
  lifetime extends across iterations.

### Cost recap

| Component | LoC | Lives in |
|---|---|---|
| `DictionaryMut` + `TokenSet` impl + `clear` | ~15 | abi-fuzz core (`dict.rs`) |
| `Tiered<S, P, L>` + `TierWeights` + `weighted_order` | ~90 | abi-fuzz core (`dict.rs`) |
| `StaticTokens` + `pick_uint`/`pick_int` | ~50 | abi-fuzz core (`dict.rs` or `dict/static.rs`) |
| `IterableDict` trait + blanket + `Tiered` impl | ~25 | abi-fuzz core (`dict.rs`) |
| `RandomGeneratorBuilder` + `dict_mut` accessor | ~60 | abi-fuzz core (`generators/mod.rs`) |
| `DictFeederInspector` | ~50 | foundry (`crates/evm/evm/src/inspectors/`) |
| Per-worker setup + loop wiring | ~30 | foundry (`crates/evm/evm/src/executors/fuzz/`) |
| **Total** | **~320** | split ~240 core / ~80 foundry |

Zero breakage: every existing `RandomGenerator::default()` /
`TokenSet::from_pairs(...)` call keeps compiling and behaving identically.

### Why this is better than the wrapped-engine alternative

We could have ported fazi's engine — `Fazi<R>` with a `BinaryHeap` corpus and
a `harness: Box<dyn FnMut(&[u8])>` callback — and let foundry hand us a
closure. That's how libFuzzer works. It would be wrong here for three reasons:

1. **Foundry already has the corpus, scheduler, RNG, and coverage** (see
   `crates/evm/evm/src/executors/corpus.rs`). Re-implementing them in
   abi-fuzz would either duplicate or fight what's there.
2. **The "input" in abi-fuzz isn't `&[u8]` — it's a typed `DynSolValue`** (or
   a `Vec<DynSolValue>` for a call sequence). A `&[u8]` callback would force
   encode-decode round-trips on every iteration.
3. **The handoff between "host observed value at runtime" and "fuzzer
   promotes value to dict" is exactly one function call per event.** Pull
   API trivially exposes that; push API has to invent a callback channel.

---

## 3. Engine-side tactics worth porting (downstream, not abi-fuzz core)

These belong in foundry's corpus loop, not in our trait surface. Listed here
because they were the original reason to read fazi.

| Tactic | Where in fazi | Where in foundry |
|---|---|---|
| **BinaryHeap corpus, scored `coverage*1024 - len`** | `corpus: BinaryHeap<Input>` in `fazi.rs` | `WorkerCorpus` queue ordering |
| **8-way tournament scheduler** | `schedule_next_seed()` in `driver.rs:191` | replaces current weighted random pick |
| **Logarithmic per-seed budget** `min + log2(len)/2 + log2(cov)/2` | `seed_budget_for()` in `driver.rs` | bounds mutations-per-seed before rotation |
| **Gradual max-input-len growth**, applied at *call sequence* level | `update_max_size()` in `driver.rs:235` | start at 1 call, grow toward N as coverage plateaus |
| **Backtrace-hash crash dedup** (top-N frames) | `fazi_has_backtrace_been_seen()` | dedup invariant-test counterexamples on `(revert reason, selector, top frames)` |
| **`corpus_metadata.json` skip-on-replay** | `CorpusMetadata.ignore_input_hashes` | exclude known-crashing seeds during corpus reload |
| **Codec fallback chain** (typed → byte-level on decode/encode failure) | `mutate_input()` in `driver.rs` | abi-fuzz's `ScheduledMutator` already does this for individual mutators returning unchanged values |
| **CMP-derived `UseCmpValue` mutator** (scan input for operand, overwrite with paired constant, both endiannesses) | `use_value_from_cmp_instruction` in `mutations.rs:439` | new `mutators/cmp_replace.rs` — closes the RedQueen gap noted in [PRIMITIVES.md](../docs/PRIMITIVES.md#L102) |

None of these need abi-fuzz changes once items 1 and 2 are in place. They
read from `Tiered` (via the standard `Dictionary` interface) and ignore the
internal mechanism entirely.

---

## What fazi does that we should **not** copy

| Anti-pattern | Why skip |
|---|---|
| `MutationGroup::Any` equal-weight strategy picker | All 12 byte mutators fire with equal probability — `MutationGroup` enum is dead code. We already learned the opposite lesson from Echidna/AFL++. Weighted picks live in `mutators/seq.rs` and the planned `WeightedScheduler`. |
| `Sha1` over the whole `COVERAGE` map every iteration | O(coverage) per testcase. Fine for libFuzzer scale; absurd for EVM (10k+ PCs per tx). Use an incremental hash or set-size comparison. |
| Per-iteration `COMPARISON_OPERANDS.clear()` | Too aggressive — we want CMP operands to *accumulate within a call sequence* (the local tier survives across calls inside one sequence; only `reset_local()` between sequences). |
| `SanCov` C ABI surface (`__sanitizer_cov_*`) | Irrelevant: our coverage comes from REVM via foundry, not from instrumented binaries. |
| `#[derive(Mutable)]` proc-macro | We already traverse via `DynSolType` reflection. A derive macro would duplicate that machinery for no gain. |
| Global statics for engine state (`COVERAGE`, `TESTCASE_COVERAGE`, `LAST_INPUT`, ...) | Forces a single-engine-per-process world. The pull-API design above avoids them entirely; per-worker state lives in per-worker `RandomGenerator` instances. |
| `[u8; 20]` SHA-1 corpus dedup | We can hash typed `DynSolValue` directly (e.g. via `alloy_dyn_abi::DynSolValue::abi_encode`). Foundry concern, not abi-fuzz's. |

---

## Implementation order

Same shape as `LAIN_LESSONS.md` — independent, ordered by ROI:

1. **`RandomGeneratorBuilder` + `IterableDict` blanket no-op** — pure
   additive ergonomics, unblocks foundry from constructing typed generators
   with weights. ~80 LoC. Ship first.
2. **`StaticTokens` wrapping `mutators::havoc::interesting_*_constants()`
   as a `Dictionary`** — exposes the boundary tables we already maintain so
   the static tier is non-empty out of the box. ~30 LoC.
3. **`Tiered<S, P, L>` + `DictionaryMut` + `promote_used()`** — the actual
   promotion policy. ~120 LoC. Foundry can wire it up incrementally:
   persistent-only first (just literals), local+promotion second.
4. **Downstream (foundry)**: tournament scheduler, log budgets, sequence
   growth, backtrace dedup, `UseCmpValue` mutator. ~150 LoC across
   `corpus.rs` and a new `mutators/cmp_replace.rs`. No abi-fuzz changes
   needed.

Total in abi-fuzz core: **~230 LoC, fully additive**, with `RandomGenerator::default()`
and the existing `Dictionary` impls (`NoDict`, `TokenSet`, `LayeredDict`,
`Arc<dyn Dictionary>`) all unchanged.

---

## References

- fazi source tree: <https://github.com/0xalpharush/fazi>
- `fazi/src/driver.rs` — corpus heap, scheduler, `update_coverage`,
  `update_max_size`, `schedule_next_seed`, `seed_budget_for`
- `fazi/src/fazi.rs` — `Fazi<R>`, `FaziBuilder`, recoverage
- `fazi/src/sancov.rs` — SanCov + CMP callbacks, `COMPARISON_OPERANDS`
- `fazi/src/mutate/mutations.rs` — `UseCmpValue`, dictionary promotion
- `fazi/src/dictionary.rs` — interesting-number tables
- abi-fuzz pieces this touches:
  - [`src/lib.rs`](../src/lib.rs) — `Generator`, `Mutator`, `Runner`, `NoDict`
  - [`src/dict.rs`](../src/dict.rs) — `Dictionary`, `TokenSet`, `LayeredDict`
  - [`src/generators/mod.rs`](../src/generators/mod.rs) — `RandomGenerator<D>`
  - [`src/mutators/havoc.rs`](../src/mutators/havoc.rs) — `interesting_*_constants` (target for `StaticTokens`)
  - [`docs/LAIN_LESSONS.md`](../docs/LAIN_LESSONS.md) — sibling doc
  - [`docs/PRIMITIVES.md`](../docs/PRIMITIVES.md) — design table this work fills in

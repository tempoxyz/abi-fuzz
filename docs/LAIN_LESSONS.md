# Lessons from `AFLplusplus/lain` for `abi-fuzz`

A focused review of the [`lain`](https://github.com/AFLplusplus/lain) typed-Rust
fuzzer (originally Microsoft, now AFLplusplus-maintained) and what we can
borrow for `abi-fuzz`.

`lain` is the closest sibling to `abi-fuzz` in the Rust fuzzing space: both are
**type-driven**, both target structured input rather than raw bytes, and both
deliberately skip coverage feedback / corpus scheduling (those are the host
fuzzer's job). Where `abi-fuzz` is built around `DynSolType` / `DynSolValue`,
`lain` is built around `#[derive(NewFuzzed, Mutatable)]` on user Rust types.

This document is the result of reading `lain` end-to-end and asking, for each
primitive: **does abi-fuzz already have an equivalent, do we want one, and at
what cost?**

---

## TL;DR — five takeaways, ~150 net lines

| # | Lessons | Effort | Status in `abi-fuzz` |
|---|---|---|---|
| 1 | `Constraints<T>` carried through every `generate` / `mutate` call | ~80 LoC | absent |
| 2 | Per-iteration *field-count budget* so most iterations are partial | ~30 LoC | partial (outer `rounds` only) |
| 3 | `Fixup` post-generation invariant hook | ~20 LoC | absent |
| 4 | Deterministic per-iteration reseed for bit-exact reproduction | ~10 LoC | half-present (need `reseed_for_iter`) |
| 5 | Two micro-tactics: 5% all-equal arrays + LE-flipped boundary numbers | ~10 LoC | absent |

Each item is independent — you can land any one of them in isolation.

Two things in `lain` we should **not** copy:

- `MutatorOperation` enum (BitFlip/Flip/Arithmetic) selected uniformly per call
  — too coarse; we already compose via `ScheduledMutator` and downstream
  consumers (foundry) want weighted picks.
- Field-count cap as `u8` (max 100) — fine for binary protocols, too small
  for ABI tuples that may have long element counts.

---

## 1. `Constraints<T>` carried through generation/mutation

**Lain:** every `new_fuzzed` / `mutate` call takes
`Option<&Constraints<RangeType>>` ([lain/src/types.rs](https://github.com/AFLplusplus/lain/blob/main/lain/src/types.rs)).
The struct is small but covers a lot of ground:

```rust
pub struct Constraints<T: Bounded + Debug> {
    pub min: Option<T>,
    pub max: Option<T>,
    pub weighted: Weighted,        // None | Min | Max → biased thirds
    pub max_size: Option<usize>,   // remaining byte budget (variable-size data)
    pub base_object_size_accounted_for: bool,
}
```

The derive macros pre-subtract the type's `max_default_object_size()` on
entry, then post-subtract the actual `serialized_size()` after each field is
generated. The remaining budget is threaded into child `new_fuzzed` calls.

**`abi-fuzz` today:** `Generator::generate(ty, rng)` and
`Mutator::mutate(ty, value, rng)` have **no constraint slot at all**. The
only way to bound a `uint256` is to write a wrapping `Generator` that
post-filters or rejects.

**Proposal:**

```rust
// abi-fuzz core addition
pub struct Constraints {
    pub min: Option<DynSolValue>,
    pub max: Option<DynSolValue>,
    pub weighted: Weighted,
    pub max_bytes: Option<usize>,
}

pub trait Generator {
    fn generate(&mut self, ty: &DynSolType, rng: &mut dyn RngCore) -> DynSolValue;

    /// Default impl: ignore constraints, call `generate`.
    fn generate_constrained(
        &mut self, ty: &DynSolType, c: Option<&Constraints>, rng: &mut dyn RngCore,
    ) -> DynSolValue {
        let _ = c;
        self.generate(ty, rng)
    }
}
```

`RandomGenerator` then implements the constrained variant for `Uint`, `Int`,
`Bytes`, `String`, `Array`, etc. Composite-type generators (tuples, structs)
clone-and-tighten the budget per child.

**Worth porting from lain:**

- The `1%` "ignore min/max" escape hatch
  ([lain/src/new_fuzzed.rs](https://github.com/AFLplusplus/lain/blob/main/lain/src/new_fuzzed.rs)).
  Over-constrained fuzzers are sterile. A 1-in-100 escape lets the fuzzer
  occasionally emit `0` or `MAX` even when the contract docs say "must be
  in `[1e18, 1e36]`" — those are exactly the values that catch off-by-one
  bounds checks.
- `Weighted::Min` / `Weighted::Max` skews the thirds-based bucket sampling
  (`gen_weighted_range` in [lain/src/mutator.rs](https://github.com/AFLplusplus/lain/blob/main/lain/src/mutator.rs#L219-L307)).
  Useful when you want "mostly small fees" or "mostly large balances".

**Cost:** ~80 lines for the type + RandomGenerator update. No core trait
break — old callers continue to work via the default impl.

---

## 2. Per-iteration field-count budget

**Lain:** at the start of every iteration, the driver calls
`mutator.random_flags()` ([lain/src/mutator.rs](https://github.com/AFLplusplus/lain/blob/main/lain/src/mutator.rs#L93-L130)):

```rust
pub fn random_flags(&mut self) {
    self.flags = MutatorFlags::default();
    self.corpus_state.reset();
    if self.rng.random_bool(0.95) {
        self.flags.field_count = Some(self.random_range(1, 100));
    }
}
```

95% of iterations cap mutation at `[1, 100)` field touches. Each `mutate`
call increments `fields_fuzzed` and child mutators check
`should_early_bail_mutation()`.

**Why this matters:** mutation isn't "rewrite everything random" — it's
"perturb a small prefix of fields and see what coverage opens up". This
maps directly to AFL's per-byte havoc-stage budget but lifts it to the
typed-field level.

**`abi-fuzz` today:** `ScheduledMutator { rounds: 1..=N }` bounds *outer*
mutation count, but a single `RecursiveMutator` call can still dive
arbitrarily deep into a tuple. There's no early-bail for nested types.

**Proposal:**

```rust
// on Runner
pub struct Runner<R: RngCore = ChaCha12Rng> {
    rng: R,
    fields_budget: Option<u32>,    // None = unbounded
    fields_mutated: u32,
}

impl<R: RngCore> Runner<R> {
    pub fn random_flags(&mut self) {
        self.fields_mutated = 0;
        self.fields_budget = if self.gen_chance(0.95) {
            Some(self.random_range(1..=100))
        } else { None };
    }

    pub fn should_early_bail(&mut self) -> bool {
        if let Some(cap) = self.fields_budget {
            self.fields_mutated >= cap
        } else { false }
    }

    pub fn note_field_mutated(&mut self) { self.fields_mutated += 1; }
}
```

`RecursiveMutator` checks `runner.should_early_bail()` before recursing into
each tuple/array element.

**Cost:** ~30 lines, single new field on `Runner`, opt-in (defaults to
unbounded so existing behavior unchanged).

---

## 3. `Fixup` — post-generation invariant repair

**Lain:** after every `new_fuzzed` for a struct, the macro emits
`value.fixup(mutator)`. The default `Fixup` impl is a no-op; users override
it to enforce invariants like "header.length = body.len()".

For Solidity, the equivalent invariants are common:

- `permit(...)`: signature must match the typed-data hash of the other args.
- `multicall(bytes[] data)`: each entry must itself be valid calldata for the
  target.
- `mint(address to, uint256 amount, bytes32 root, bytes32[] proof)`:
  `proof` must be a valid Merkle proof of `(to, amount)` against `root`.

Today the only way to express this in `abi-fuzz` is to write a wrapping
`Generator`. That requires re-implementing all the leaf logic and is
brittle.

**Proposal:**

```rust
pub trait Fixup {
    fn fixup(&self, value: &mut DynSolValue, rng: &mut dyn RngCore);
}

pub struct NoFixup;
impl Fixup for NoFixup {
    fn fixup(&self, _value: &mut DynSolValue, _rng: &mut dyn RngCore) {}
}

pub struct RandomGenerator<D: Dictionary = NoDict, F: Fixup = NoFixup> {
    /* existing fields */
    pub fixup: F,
}

// inside RandomGenerator::generate:
let mut value = /* ... build ... */;
self.fixup.fixup(&mut value, rng);
value
```

Foundry then implements `Fixup` per cheatcode / per common pattern (or per
function signature) and plugs it in once at corpus build time.

**Cost:** ~20 lines core, plus one extra type parameter on
`RandomGenerator`. The type parameter has a `NoFixup` default so existing
code is source-compatible.

---

## 4. Deterministic per-iteration reseed

**Lain:** ([lain/src/driver.rs](https://github.com/AFLplusplus/lain/blob/main/lain/src/driver.rs#L212-L239))

```rust
let mut root_rng = StdRng::seed_from_u64(driver.seed());
let thread_seed: u64 = root_rng.random();    // per-thread fan-out
loop {
    let new_seed = thread_seed.wrapping_add(driver.num_iterations());
    mutator.rng = StdRng::seed_from_u64(new_seed);
    /* ... fuzz one iteration ... */
}
```

Any crash replays from `(thread_seed, iter_count)`. The driver also has a
`set_to_reproduce_mode(start, end)` toggle that walks a single
`[start, end)` window for triage.

**`abi-fuzz` today:** `Runner::seeded([u8; 32])` gives a deterministic
ChaCha12 stream, but there's no per-iteration reseed — the same `Runner`
just keeps drawing. Foundry papers over this with its own
`FuzzRunMetadata { seed, run, worker }` JSON, but the chain from "JSON
metadata" → "exact RNG state" is built ad-hoc per call site.

**Proposal:**

```rust
impl<R: RngCore> Runner<R> {
    /// Replace the inner RNG with a fresh ChaCha12 stream seeded from
    /// `(thread_seed, iter)`. Matches lain's per-iteration model.
    pub fn reseed_for_iter(&mut self, thread_seed: [u8; 32], iter: u64) {
        let mut seed = thread_seed;
        let bytes = iter.to_le_bytes();
        for (i, b) in bytes.iter().enumerate() {
            seed[i] ^= *b;
        }
        // Replace inner RNG. Concrete type required; one impl per RNG.
        // ...
    }
}
```

Foundry then calls `runner.reseed_for_iter(worker_seed, run)` at the start
of each invariant call, and the existing `FuzzRunMetadata` JSON becomes
**directly** replayable: `Runner::seeded(meta.worker_seed_bytes)` + N calls
to `reseed_for_iter(...)`.

**Cost:** ~10 lines + a one-line foundry change at the call site.

---

## 5. Two micro-tactics in `RandomGenerator`

### 5a. 5% "all elements equal" arrays

**Lain:** `CHANCE_TO_REPEAT_ARRAY_VALUE = 0.05` for both `Vec<T>` and
`[T; N]` ([lain/src/new_fuzzed.rs](https://github.com/AFLplusplus/lain/blob/main/lain/src/new_fuzzed.rs#L44-L295)).
With probability 5%, generate one element and clone it across the rest of
the slice.

**Why:** uniform random arrays almost never hit the "all entries equal"
bug class. Off-by-one bounds checks (`for (i = 0; i < arr.length - 1; i++)
require(arr[i] == arr[i+1])`) only fail when you accidentally satisfy the
precondition. Lain's 5% path turns a near-impossible draw into a
one-in-twenty event.

**Proposal:** add to `RandomGenerator`'s `Array` / `FixedArray` branch:

```rust
DynSolType::Array(inner) => {
    let len = rng.random_range(0..=self.max_array_len);
    if rng.random_bool(0.05) && len > 0 {
        let single = self.generate(inner, rng);
        DynSolValue::Array(vec![single; len])
    } else {
        DynSolValue::Array((0..len).map(|_| self.generate(inner, rng)).collect())
    }
}
```

**Cost:** ~5 lines.

### 5b. LE-flipped boundary numbers

**Lain:** ([lain/src/dangerous_numbers.rs](https://github.com/AFLplusplus/lain/blob/main/lain/src/dangerous_numbers.rs))

```rust
static DANGEROUS_NUMBERS_U16: &[u16] = &[
    u16::MIN, u16::MAX,
    i16::MAX as u16,            // 0x7FFF (BE-style boundary)
    (i16::MAX as u16) + 1,      // 0x8000
    0xff7f,                     // little-endian 0x7FFF
    0x0080,                     // little-endian 0x80
];
```

Every signed-boundary value is included in *both* byte orders.

**Why for Solidity:** EVM is always big-endian on the wire, so naively this
seems irrelevant. But contracts frequently downcast (`uint256 → uint128`),
re-encode (`abi.encodePacked`), or consume `bytes32` slices in assembly,
where byte-order bugs are common. Including the byte-swapped boundaries in
`abi-fuzz`'s interesting tables gives the fuzzer those exact values for
free.

**`abi-fuzz` today:** `mutators/havoc.rs::interesting_256_constants()` has
the boundary values but only in big-endian form.

**Proposal:** add the byte-swapped variants of every boundary to
`interesting_*_constants()`. Pure data change, no logic change.

**Cost:** ~5 lines, regenerated tables.

---

## What `lain` deliberately does NOT have (and we don't need)

| Feature | Why lain skips it | What `abi-fuzz` does |
|---|---|---|
| Coverage feedback | Host fuzzer (AFL++) provides it | foundry side via `EvmFuzzState` / sancov |
| Corpus queue / scheduler | Host fuzzer's job | foundry side via `WorkerCorpus` / corpus mutators |
| Cross-input subtree splice | Not implemented | We have `SpliceMutator` |
| Dictionary injection | Not implemented | We have `Dictionary` trait + downstream literals/coverage feeds |
| Mutation stage rotation (deterministic walk → havoc) | Not implemented | `ScheduledMutator` + downstream weights |
| Grammar / format-aware mode | Out of scope | `DynSolType` *is* our grammar |

---

## What `abi-fuzz` already has that `lain` does NOT

Worth noting because it shapes the boundary:

- **Typed splice** (`SpliceMutator` + `Dictionary` consulted at every
  random subtree node).
- **Sequence-level mutators** (`mutators/seq.rs`: swap, delete, splice,
  weighted_pick) used by foundry for invariant call sequences.
- **Echidna-style generators** (`generators/echidna.rs`) — boundary bias
  + power-of-two neighborhoods.
- **Shrinkers** (`shrink.rs`) — type-driven minimization that lain skips
  entirely.

---

## Implementation order suggestion

If we land these incrementally, the cheap-and-independent wins go first
because none of them block the others:

1. **5% repeat-array path + LE-flipped boundaries** — pure data/branch
   additions inside `RandomGenerator` and `mutators/havoc.rs`. Zero API
   surface change. ~10 LoC. Ship today.
2. **`Runner::reseed_for_iter` + `Runner::random_flags`** — one new method
   each on `Runner`, opt-in. ~40 LoC. Foundry can adopt at its own pace.
3. **`Fixup` trait** — adds one type parameter to `RandomGenerator` (with
   `NoFixup` default), surfaces a clean seam for foundry's permit /
   multicall / Merkle-proof patterns. ~20 LoC.
4. **`Constraints` + `generate_constrained`** — biggest API change but
   default-impl additive. ~80 LoC. Probably worth a minor version bump
   when shipped.

Total: ~150 LoC core, no new deps, every addition is back-compat through
default impls.

---

## References

- `lain` source tree: <https://github.com/AFLplusplus/lain>
- `lain/src/traits.rs` — `NewFuzzed`, `Mutatable`, `SerializedSize`
- `lain/src/types.rs` — `Constraints<T>`, `Weighted`
- `lain/src/mutator.rs` — `Mutator<R>`, `random_flags`, `gen_weighted_range`,
  primitive `mutate<T>`
- `lain/src/new_fuzzed.rs` — `Vec<T>` / `[T; N]` generation, repeat-element
  path, budget threading
- `lain/src/mutatable.rs` — slice/string mutation, grow/shrink,
  `advanced_resize`
- `lain/src/dangerous_numbers.rs` — interesting-value tables
- `lain/src/driver.rs` — driver loop, per-iteration reseed, reproduce mode
- `lain_derive/src/mutations.rs` — proc-macro entry points and constraint
  prelude generation

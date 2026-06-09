# Pull-API worked example: `SeqMutator` + `TxMutator`

Companion to [`FAZI_LESSONS.md`](../docs/FAZI_LESSONS.md) § 2 ("Pull-API design"). That doc argues the
*shape* of the boundary; this one shows the concrete fix for foundry's
`new_inputs` corpus-mutation loop, where push-leakage hides as
closures-rebuilt-per-call.

## The smell

Foundry's invariant `new_inputs` is a 130-line `match` over a local
`MutationType` enum. Each arm:

- picks `primary` / `secondary` from `in_memory_corpus`,
- builds `fresh` / `mutate_item` closures inline,
- calls one of `abi_fuzz::mutators::seq::{splice,interleave,prefix_replace,...}`,
- threads `self`-bound state (`abi_mutate`, `generated_tx`, `targets`,
  `fuzz_state`) through every closure.

Every `MutationType` variant is 1:1 with abi-fuzz's existing
[`ListMutation`](../src/mutators/seq.rs#L19) — foundry is reimplementing the dispatch.
The closures-per-call pattern is the push-leakage:

1. Foundry must **know every mutator name** to write the match.
2. Foundry must **thread `&mut self` through every closure**, fighting the
   borrow checker (`abi_mutate` and `generated_tx` both want `&mut self`,
   the donor pool wants `&self.in_memory_corpus`).
3. Foundry must **pre-pick the donor** even for variants that don't use it
   (Repeat / Swap / Delete / Item / Prefix / Suffix).

The fix is one stateful mutator object, built once, that implements
`SeqMutator<BasicTxDetails>` — same trait shape we already use for
`Mutator<DynSolValue>` in abi-fuzz core ([src/lib.rs:82](../src/lib.rs#L82)).

## abi-fuzz additions

Four traits + one default impl, all in [`src/mutators/seq.rs`](../src/mutators/seq.rs).
None of them break existing callers — the closure-taking
`ListMutator::mutate` keeps working.

### Three small traits

```rust
// abi-fuzz core: src/mutators/seq.rs additions

use std::convert::Infallible;
use rand::RngCore;

/// Caller-supplied donor source. Returns `None` when no donor exists
/// (e.g. corpus has only one entry, or this mutation doesn't need one).
///
/// Implementations that need shared state across draws own it inside.
pub trait DonorPool<T: Clone> {
    fn pick(&mut self, rng: &mut dyn RngCore) -> Option<&[T]>;
}

// Blanket impl for the common case: a closure that returns a slice.
impl<T: Clone, F> DonorPool<T> for F
where F: FnMut(&mut dyn RngCore) -> Option<&[T]>
{
    fn pick(&mut self, rng: &mut dyn RngCore) -> Option<&[T]> { self(rng) }
}

/// Produces a fresh element of `T`. Used by `Prefix` / `Suffix`.
///
/// One trait per concern so a single type can implement both `FreshFactory`
/// and `ItemMutator` without naming collisions (see `TxMutator` below).
pub trait FreshFactory<T> {
    fn fresh(&mut self, rng: &mut dyn RngCore) -> T;
}

impl<T, F: FnMut(&mut dyn RngCore) -> T> FreshFactory<T> for F {
    fn fresh(&mut self, rng: &mut dyn RngCore) -> T { self(rng) }
}

/// Mutates a single element in-place. Used by `ListMutation::Item`.
pub trait ItemMutator<T> {
    fn mutate_item(&mut self, value: &mut T, rng: &mut dyn RngCore);
}

impl<T, F: FnMut(&mut T, &mut dyn RngCore)> ItemMutator<T> for F {
    fn mutate_item(&mut self, value: &mut T, rng: &mut dyn RngCore) {
        self(value, rng)
    }
}
```

### The `SeqMutator<T>` trait

```rust
/// A configured sequence mutator.
///
/// Implementations own their weights, their fresh-item generator, and their
/// item-level mutator. The caller passes only the per-call inputs: the
/// current list, the donor pool, and the RNG.
///
/// This is the pull-API surface for sequence mutation — analogous to the
/// existing `Mutator<DynSolValue>` for value-level mutation.
pub trait SeqMutator<T: Clone> {
    fn mutate_sequence(
        &mut self,
        list: &[T],
        pool: &mut dyn DonorPool<T>,
        rng: &mut dyn RngCore,
    ) -> Option<ListMutationResult<T>>;
}
```

### `ListMutator::mutate_with_pool`

The piece that lets a `SeqMutator` impl defer to the existing dispatch
without re-picking the donor for variants that don't need it:

```rust
impl<'a> ListMutator<'a> {
    /// Like [`ListMutator::mutate`], but draws the donor from `pool` only
    /// for the mutations that actually need one (`Splice`, `Interleave`).
    /// Skips the corpus draw entirely for the other six variants.
    pub fn mutate_with_pool<T: Clone, E>(
        &self,
        list: &[T],
        pool: &mut dyn DonorPool<T>,
        rng: &mut dyn RngCore,
        fresh: impl FnMut(&mut dyn RngCore) -> Result<T, E>,
        mutate_item: impl FnMut(&mut T, &mut dyn RngCore) -> Result<(), E>,
    ) -> Result<Option<ListMutationResult<T>>, E> {
        let Some(mutation) = weighted_pick(self.weights, rng).copied() else {
            return Ok(None);
        };
        let donor = matches!(mutation, ListMutation::Splice | ListMutation::Interleave)
            .then(|| pool.pick(rng))
            .flatten();
        let Some(list) = self.mutate_with(mutation, list, donor, rng, fresh, mutate_item)?
        else {
            return Ok(None);
        };
        Ok(Some(ListMutationResult { mutation, list }))
    }
}
```

### `ListSeqMutator<G, M>` — default `SeqMutator` impl

Bundles a `FreshFactory` and an `ItemMutator` into a single `SeqMutator`,
on top of the existing `ListMutator`. Foundry can use it directly when its
factory and item-mutator are different types; the more common case
(`TxMutator` below) is one type implementing both roles.

```rust
/// Default `SeqMutator` built on top of `ListMutator`. Bundles a fresh-item
/// factory and an item-level mutator so callers don't re-pass them per call.
pub struct ListSeqMutator<G, M> {
    pub weights: &'static [(ListMutation, u32)],
    pub repeat_count: std::ops::Range<usize>,
    pub generator: G,
    pub item_mutator: M,
}

impl<T, G, M> SeqMutator<T> for ListSeqMutator<G, M>
where T: Clone, G: FreshFactory<T>, M: ItemMutator<T>
{
    fn mutate_sequence(
        &mut self,
        list: &[T],
        pool: &mut dyn DonorPool<T>,
        rng: &mut dyn RngCore,
    ) -> Option<ListMutationResult<T>> {
        let mutator = ListMutator {
            weights: self.weights,
            repeat_count: self.repeat_count.clone(),
        };
        let g = &mut self.generator;
        let m = &mut self.item_mutator;
        let res: Result<_, Infallible> = mutator.mutate_with_pool(
            list, pool, rng,
            |rng| Ok(g.fresh(rng)),
            |t, rng| { m.mutate_item(t, rng); Ok(()) },
        );
        res.unwrap()
    }
}
```

## foundry side: `TxMutator` as `SeqMutator<BasicTxDetails>`

One stateful struct, built in `FuzzedExecutor::new`, plays both roles via
trait impls — no closures captured per call.

```rust
// foundry side: crates/evm/evm/src/executors/fuzz/tx_mutator.rs

use std::sync::Arc;
use abi_fuzz::{
    Generator,
    dict::{StaticTokens, Tiered, TokenSet},
    generators::RandomGenerator,
    mutators::seq::{
        DonorPool, FreshFactory, ItemMutator, ListMutation,
        ListMutationResult, ListMutator, SeqMutator,
    },
};
use rand::RngCore;

pub struct TxMutator {
    rand_gen: RandomGenerator<Tiered<StaticTokens, TokenSet, TokenSet>>,
    targets:  Arc<FuzzRunIdentifiedContracts>,
    fuzz_state: Arc<InvariantFuzzState>,
    weights:  &'static [(ListMutation, u32)],
}

impl TxMutator {
    pub fn new(
        rand_gen: RandomGenerator<Tiered<StaticTokens, TokenSet, TokenSet>>,
        targets:  Arc<FuzzRunIdentifiedContracts>,
        fuzz_state: Arc<InvariantFuzzState>,
        weights:  &'static [(ListMutation, u32)],
    ) -> Self {
        Self { rand_gen, targets, fuzz_state, weights }
    }

    /// Produce a single fresh tx from `rand_gen`. Equivalent to the old
    /// `FuzzedExecutor::generated_tx`.
    pub fn generated_tx(&mut self, rng: &mut dyn RngCore) -> BasicTxDetails {
        /* ... lifted verbatim from FuzzedExecutor::generated_tx ... */
        todo!()
    }

    /// ABI-level mutation: re-randomize one tx's args using the dictionary
    /// in `rand_gen`. Equivalent to the old `FuzzedExecutor::abi_mutate`.
    fn abi_mutate(&mut self, tx: &mut BasicTxDetails, function: &Function, rng: &mut dyn RngCore) {
        /* ... lifted verbatim, but using self.rand_gen instead of plumbing ... */
        todo!()
    }
}

// Role 1: produce a fresh BasicTxDetails when ListMutation::{Prefix,Suffix}
// needs new elements.
impl FreshFactory<BasicTxDetails> for TxMutator {
    fn fresh(&mut self, rng: &mut dyn RngCore) -> BasicTxDetails {
        self.generated_tx(rng)
    }
}

// Role 2: mutate one BasicTxDetails in-place when ListMutation::Item fires.
impl ItemMutator<BasicTxDetails> for TxMutator {
    fn mutate_item(&mut self, tx: &mut BasicTxDetails, rng: &mut dyn RngCore) {
        if let (_, Some(function)) = self.targets.targets().fuzzed_artifacts(tx)
            && !function.inputs.is_empty()
        {
            self.abi_mutate(tx, function, rng);
        }
    }
}

// Combining both roles: TxMutator is the SeqMutator.
impl SeqMutator<BasicTxDetails> for TxMutator {
    fn mutate_sequence(
        &mut self,
        list: &[BasicTxDetails],
        pool: &mut dyn DonorPool<BasicTxDetails>,
        rng: &mut dyn RngCore,
    ) -> Option<ListMutationResult<BasicTxDetails>> {
        let mutator = ListMutator::new(self.weights);
        let res: Result<_, std::convert::Infallible> = mutator.mutate_with_pool(
            list, pool, rng,
            |rng| Ok(self.generated_tx(rng)),
            |t, rng| { self.mutate_item(t, rng); Ok(()) },
        );
        res.unwrap()
    }
}
```

> Note the `&mut self` reborrow inside `mutate_sequence`: both closures
> capture `&mut self`, but they fire one at a time (they're inside
> `mutator.mutate_with_pool`'s sequential body, not concurrent). The
> borrow checker accepts this because `FnMut` closures may re-borrow on
> each call. If you hit "captured here previously by mutable reference",
> the fix is to inline `mutate_with_pool` and use `self.generated_tx` /
> `self.mutate_item` directly without intermediate closures — same
> behaviour, simpler borrow profile.

## The collapsed `new_inputs`

```rust
// foundry side: replaces today's 130-line new_inputs

#[instrument(skip_all)]
pub fn new_inputs(
    &mut self,
    test_runner: &mut Runner,
    _fuzz_state: &InvariantFuzzState,
    _targeted_contracts: &FuzzRunIdentifiedContracts,
) -> Result<Vec<BasicTxDetails>> {
    if !self.config.is_coverage_guided() || self.in_memory_corpus.is_empty() {
        return Ok(vec![self.tx_mutator.generated_tx(test_runner.rng())]);
    }
    self.evict_oldest_corpus()?;

    // Pick the primary; remember its uuid for telemetry.
    let rng = test_runner.rng();
    let primary_idx = rng.random_range(0..self.in_memory_corpus.len());
    let primary = &self.in_memory_corpus[primary_idx];
    self.current_mutated = Some(primary.uuid);
    let src = primary.tx_seq.clone();

    // Donor pool borrows `&self.in_memory_corpus` immutably — disjoint
    // from the `&mut self.tx_mutator` borrow that follows, so the borrow
    // checker is happy.
    let corpus = &self.in_memory_corpus;
    let mut pool = |rng: &mut dyn RngCore| -> Option<&[BasicTxDetails]> {
        corpus.get(rng.random_range(0..corpus.len())).map(|c| &c.tx_seq[..])
    };

    let mut seq = self.tx_mutator
        .mutate_sequence(&src, &mut pool, rng)
        .map(|r| {
            trace!(target: "corpus", "{:?} on {}", r.mutation, primary.uuid);
            r.list
        })
        .unwrap_or_else(|| vec![self.tx_mutator.generated_tx(rng)]);

    if seq.is_empty() {
        seq.push(self.tx_mutator.generated_tx(rng));
    }
    self.fixup_sequence(&mut seq);
    Ok(seq)
}
```

130 lines → ~25. No `MutationType` enum, no per-arm closure-rebuilding,
no `match`.

## Why this is the *right* version of "build once"

1. **The closures-per-call shape was never the API** — it was a
   conservative-trait workaround in the original `ListMutator::mutate`
   commit. `FreshFactory` / `ItemMutator` are the names those parameters
   always wanted.
2. **`TxMutator` plays both roles via one struct** — `FreshFactory` for
   `Prefix`/`Suffix`, `ItemMutator` for `Item`. No need for two objects.
3. **The borrow problem disappears structurally** — `TxMutator` owns the
   pieces `abi_mutate` and `generated_tx` need (`rand_gen`, `targets`,
   `fuzz_state`). The corpus loop borrows `&mut self.tx_mutator`
   *disjointly* from `&self.in_memory_corpus`.
4. **`MutationType` enum goes away** — foundry never names a variant. The
   weights table is the only thing foundry hands to abi-fuzz;
   `ListMutation` lives entirely there.
5. **`SeqMutator<T>` is reusable** — same trait covers byte sequences
   (`SeqMutator<u8>`), token streams, anything else with the same shape.
   Today every consumer reimplements the `match`.

## How this composes with `Tiered`

`TxMutator::abi_mutate` calls `self.rand_gen.generate(...)`, which already
pulls from the three-tier `Tiered<StaticTokens, TokenSet, TokenSet>` via
the existing `Dictionary` consultation at
[generators/mod.rs:77](../src/generators/mod.rs#L77).
The per-iteration handshake (`reset_local` / `feed_local` / `promote_used`)
is identical to the foundry loop in
[`FAZI_LESSONS.md`](../docs/FAZI_LESSONS.md) § 2 — `TxMutator` owns the `RandomGenerator`, so the
methods forward as `self.tx_mutator.rand_gen.reset_local()` etc., or even
better, expose them as methods on `TxMutator` itself:

```rust
impl TxMutator {
    pub fn reset_local(&mut self)  { self.rand_gen.reset_local() }
    pub fn promote_used(&mut self) { self.rand_gen.promote_used() }
    pub fn feed_local(&mut self, ty: DynSolType, v: DynSolValue) {
        self.rand_gen.feed_local(ty, v)
    }
}
```

The full per-iteration foundry loop becomes:

```rust
for iter in 0..fuzz_runs {
    self.tx_mutator.reset_local();              // clear local dict tier
    let seq = self.new_inputs(rng, ...)?;        // SeqMutator-driven
    let outcome = self.execute(&seq)?;           // EVM inspector feeds local
    if outcome.new_coverage {
        self.tx_mutator.promote_used();          // graduate local → persistent
    }
}
```

One stateful mutator, one pool, one per-call method. That's the pull API.

## Cost

| Component | LoC | Lives in |
|---|---|---|
| `DonorPool<T>`, `FreshFactory<T>`, `ItemMutator<T>` + blanket FnMut impls | ~25 | abi-fuzz `src/mutators/seq.rs` |
| `SeqMutator<T>` trait | ~10 | abi-fuzz `src/mutators/seq.rs` |
| `ListMutator::mutate_with_pool` | ~20 | abi-fuzz `src/mutators/seq.rs` |
| `ListSeqMutator<G, M>` default impl | ~25 | abi-fuzz `src/mutators/seq.rs` |
| **abi-fuzz total (additive, no breakage)** | **~80** | |
| `TxMutator` struct + three trait impls + `reset_local`/etc. forwarders | ~120 | foundry `crates/evm/evm/src/executors/fuzz/tx_mutator.rs` |
| `new_inputs` rewrite (130 → 25) | **−105 net** | foundry `crates/evm/evm/src/executors/corpus.rs` |
| **foundry net** | **+~15** | one new file, one method shrunk |

Foundry stays roughly even on total line count but the *shape* is right:
one stateful object, one trait method per call site, the loop reads top to
bottom with no inline dispatch table.

## References

- [`src/mutators/seq.rs`](../src/mutators/seq.rs) — `ListMutator`, `ListMutation`, `weighted_pick`
- [`src/lib.rs`](../src/lib.rs) — existing `Generator` / `Mutator` / `Runner` traits
- [`docs/FAZI_LESSONS.md`](../docs/FAZI_LESSONS.md) — § 2 pull-API motivation and the
  `Tiered` / `RandomGeneratorBuilder` plumbing this builds on
- [`docs/LAIN_LESSONS.md`](../docs/LAIN_LESSONS.md) — `Constraints` / `Fixup` traits that follow
  the same "one stateful object per concern" pattern

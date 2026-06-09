# Consolidated set of generators / mutators / shrinkers

A reference list of distinct primitives across the four most-cited fuzzers in
the space, deduplicated and mapped onto `DynSolType` / `DynSolValue` semantics.

This is **not** what `abi-fuzz` ships in core. The core deliberately exposes
only `Generator`, `Mutator`, `RandomGenerator`, `ScheduledMutator`, and the
`sampler::*` helpers. Everything below is what a user/contrib crate would
implement on top.

## Generators (fresh inputs from a `DynSolType`)

| Name | Source | Behavior |
|---|---|---|
| `RandomGenerator` | this crate | Uniform sampling over the full type domain. |
| `WeightedGenerator` | foundry, Echidna | Boundary bias: `0`, `MAX`, `MIN`, `±1`, sign bit. |
| `SmallValueGenerator` | Echidna, Hypothesis | Bias toward `\|x\| < 1024`. |
| `PowerOfTwoGenerator` | Echidna | Bias toward `2^k` neighborhoods, `k ∈ [20, bits]`. |
| `DictGenerator<T>` | LibAFL, AFL++, Echidna | Splice values from a `Tokens` dictionary. |
| `FixturesGenerator` | foundry, Hypothesis `sampled_from` | Return a known value with weight `p`, else fall back. |
| `RecursiveGenerator` | Hypothesis `recursive` | Bounded depth for self-referential composite types. |

## Atomic mutators (one mutation per call)

### Numeric (`uint`, `int`)

| Name | Source | Behavior |
|---|---|---|
| `BitFlipMutator` | AFL++ | Flip one random bit. |
| `IncrementDecrement` | AFL++, foundry | `±1`. |
| `ArithMutator` | AFL++ | `±N` for `N ∈ INTERESTING_8/16/32`. |
| `InterestingValueMutator` | AFL++, foundry | Overwrite N bytes with a value from `INTERESTING_8/16/32`. |
| `GaussianNoiseMutator` | foundry | Scale magnitude by `1 ± N(0, σ²)` with σ from `THREE_SIGMA_MULTIPLIERS`. |
| `BoundMutator` | foundry | Resample uniformly inside `[min, max]`. |
| `EchidnaDeltaMutator` | Echidna `mutateNum` | `x ± Uniform[0, x]` with 10% trigger. |

### Address / Function

| Name | Source | Behavior |
|---|---|---|
| `BitFlipMutator` | AFL++ | Flip one random bit (already general). |
| `AddressDictReplace` | foundry, LibAFL | Replace with a known address from dictionary / sender filter. |
| `RegenerateMutator` | Echidna (bool) | Throw away and resample fresh. |

### `bytes` / `string`

| Name | Source | Behavior |
|---|---|---|
| `BlockCloneMutator` | AFL++ | Duplicate a random byte range and insert. |
| `BlockOverwriteMutator` | AFL++ | Overwrite a random range with random / interesting bytes. |
| `BlockDeleteMutator` | AFL++, Echidna | Delete a random byte range. |
| `TokenSplice<T>` | LibAFL, AFL++ | Splice a token's content at a random offset. |
| `NullifyMutator` | Echidna `addNulls` | Overwrite random bytes with `\0`. |

### Arrays / tuples / structs

| Name | Source | Behavior |
|---|---|---|
| `ListExpandMutator` | Echidna `expandRandList` | Duplicate one element K times. |
| `ListDeleteMutator` | Echidna `deleteRandList` | Remove one element. |
| `ListSwapMutator` | Echidna `swapRandList` | Swap two elements. |
| `ListSpliceMutator` | Echidna `spliceAtRandom` | Splice prefix(a) + suffix(b) (cross-input). |
| `ListInterleaveMutator` | Echidna `interleaveAtRandom` | Element-wise `zip` of two corpora. |
| `ElementMutator<M>` | foundry, Hypothesis | Pick random element and recursively apply `M`. |
| `RegenerateMutator` | universal | Replace one element with a fresh value. |

### Token (LibAFL "extras")

| Name | Source | Behavior |
|---|---|---|
| `TokenReplace<T>` | LibAFL, AFL++ | Replace a leaf with a typed token. |
| `TokenInsert<T>` | LibAFL, AFL++ | Insert a token element into an array. |
| `TokenSplice<T>` | LibAFL, AFL++ | Splice token content into bytes/string. |

## Schedulers / composers

| Name | Source | Behavior |
|---|---|---|
| `ScheduledMutator` | LibAFL `StdScheduledMutator`, this crate | Pick uniformly from inner stages, apply `N` times. |
| `WeightedScheduler` | LibAFL, AFL++, Echidna | Per-mutator weights. |
| `MOptScheduler` | AFL++ MOpt | Particle-swarm-optimized weights with online learning. |
| `DeterministicWalker` | AFL++ deterministic stages | Walk every position with strides `1/1, 2/1, 4/1, 8/8, 16/8, 32/8`. |

## Shrinkers (counterexample minimization)

| Name | Source | Behavior |
|---|---|---|
| `ShrinkToZero` | QuickCheck, Hypothesis, Echidna | Numeric → uniform draw from `[0, x]`. |
| `ShrinkToFalse` | QuickCheck, Echidna | `bool` → `false`. |
| `ShrinkAddress` | Echidna | Replace with `{0, 0xdeadbeef}`. |
| `ShrinkBytesNullify` | Echidna `addNulls` | Overwrite random bytes with `\0`. |
| `ShrinkShorter` | QuickCheck, Hypothesis | Drop suffix / drop one element. |
| `ShrinkRecursive` | universal | Apply per-component shrink to tuples/structs. |
| `DeltaDebug` | Hypothesis | Conjecture-style byte-stream interval deletion. |

## `Tokens` (LibAFL dictionary) implementations

| Name | Source | Behavior |
|---|---|---|
| `InMemoryTokens` | LibAFL `Tokens` | `HashMap<DynSolType, IndexSet<...>>`. |
| `NeighborhoodExpander<T>` | Echidna `enhanceConstants` | For each `uint/int` seed, expand to `±3` at all widths; for each `bytes/string`, generate zero-padded `bytesN` variants. |
| `CoverageFedTokens<T>` | foundry `EvmFuzzState`, AFL++ CmpLog/RedQueen | Insert words observed during execution (storage diffs, return data, PUSH bytes, sancov trace-cmp). |

## Mapping of which fuzzer ships which primitive

```diagram
                          AFL++   QC    Hyp   Echidna  abi-fuzz core
─────────────────────────────────────────────────────────────────────
RandomGenerator             ✓      ✓     ✓      ✓        ✓
WeightedGenerator           ✓      –     ✓      ✓        impl
SmallValueGenerator         –      –     ✓      ✓        impl
PowerOfTwoGenerator         –      –     –      ✓        impl
DictGenerator               ✓      –     –      ✓        impl
HavocMutator                ✓      –     –      partial  impl
TokenReplace/Insert/Splice  ✓      –     –      –        impl
ListExpand/Delete/Swap      ✓ (bytes)–   –      ✓        impl
ListSplice/Interleave       ✓ (bytes)–   –      ✓        impl
GaussianNoise               –      –     –      –        impl
ShrinkToZero/False/Shorter  –      ✓     ✓      ✓        impl
DeltaDebug shrinker         ✓      –     ✓      –        impl
WeightedScheduler           ✓      –     –      ✓        impl
MOptScheduler               ✓      –     –      –        impl
DeterministicWalker         ✓      –     –      –        impl
NeighborhoodExpander        –      –     –      ✓        impl
CoverageFedTokens           ✓      –     –      ✓        impl
─────────────────────────────────────────────────────────────────────
"impl" = downstream user implements the trait; not in core.
```

# abi-fuzz

Minimal type-driven fuzzing primitives for Solidity ABIs.

The crate centers on two traits:

- `Generator` produces fresh `DynSolValue`s from `DynSolType`s.
- `Mutator` changes existing `DynSolValue`s while preserving their ABI type.

Built-in generators, mutators, dictionaries, and samplers are deliberately
small and composable so downstream fuzzers can choose their own biasing,
scheduling, corpus, and feedback strategy.

The crate is not published to crates.io yet; depend on it from git:

```toml
[dependencies]
abi-fuzz = { git = "https://github.com/tempoxyz/abi-fuzz" }
```

Requires Rust 1.88 or newer.

```rust
use abi_fuzz::{Generator, generators::RandomGenerator};
use alloy_json_abi::Function;

let func = Function::parse("transfer(address,uint256)").unwrap();
let mut rng = abi_fuzz::Runner::random();
let calldata = RandomGenerator::default().generate_calldata(&func, &mut rng);
```

## What's in the box

| Item | Purpose |
|---|---|
| `Catalog<I>` | Cache ABI input types and look up every function matching a selector. |
| `Runner` | Seedable RNG holder (`Runner::random()`, `Runner::seeded(seed)`). |
| `resources::Index<K, C>` | Look up calls that produce or consume a resource kind. |
| `resource_schema!` | Declare typed tables and enumerate resources defined by the input. |
| `trait Generator` | Produce a `DynSolValue` from a `DynSolType`. |
| `Constraints` | Min/max, length and exclusion bounds for `Generator::generate_constrained`. |
| `trait ValueGenerator<T>` | Non-ABI sibling of `Generator` for host-side values (e.g. transaction envelopes). |
| `trait Mutator` | Mutate an existing `DynSolValue` in a type-preserving way. |
| `RandomGenerator` | Uniform, mixed, or dictionary-biased sampling over ABI type domains. |
| `EchidnaGenerator` | Echidna-style integer bucket sampling. |
| `ScheduledMutator` | Pick a uniformly random number of inner mutators per call (LibAFL `StdScheduledMutator`). |
| `RecursiveMutator` / `SpliceMutator` | Type-preserving value mutation and dictionary-backed subtree splicing. |
| `AbiMutator` | Apply a value mutator to function arguments or whole calldata. |
| `FieldMutator` | Weighted pick of a caller-defined field/action to mutate. |
| `mutators::seq` | Sequence-level operations (splice, repeat, interleave, delete, swap) for call sequences. |
| `mutators::havoc` | Byte-level havoc primitives (bit flips, interesting constants, arithmetic). |
| `Dictionary` / `TokenSet` / `LayeredDict` | Typed value dictionaries for generation and mutation bias. |
| `generators::sampler::*` | Per-type sampling functions (`sample_uint`, `sample_bytes`, etc.) so you don't re-derive bit-width math when writing your own generator. |

## Try it

```bash
cargo test
cargo run --example tokens
```

## Why composable?

Production fuzzers want different things:

- **Property-based testing** (Hypothesis/QuickCheck-style) wants boundary bias and shrinking.
- **Coverage-guided** (AFL++/LibAFL/foundry) wants a token dictionary, havoc, splice.
- **Smart-contract fuzzers** (Echidna, Medusa, foundry-invariant) want per-call sequencing, sender filters, pSynthA-style dictionary mixing.

Bundling all of that here would force opinionated choices on every user.
Instead, ship the two traits and let consumers compose:

```rust
use abi_fuzz::{Generator, generators::RandomGenerator};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::Address;
use rand::{Rng, RngCore};

// Custom generator: bias addresses toward a known set, delegate everything else
// (including composites, which recurse through `inner`) to `RandomGenerator`.
struct MyGen {
    known: Vec<Address>,
    inner: RandomGenerator,
}

impl Generator for MyGen {
    fn generate(&mut self, ty: &DynSolType, rng: &mut dyn RngCore) -> DynSolValue {
        if matches!(ty, DynSolType::Address) {
            return DynSolValue::Address(self.known[rng.random_range(0..self.known.len())]);
        }
        self.inner.generate(ty, rng)
    }
}
```

Note that composite types handled by `inner` recurse through `inner`, not
`MyGen`, so addresses nested in tuples or arrays are not biased. To bias nested
leaves too, handle the composite variants in `MyGen` and recurse through
`self.generate`.

## Recipe

The repo's `examples/tokens.rs` file is a copy-pasteable implementation of a
LibAFL-style `Tokens` map, token replacement/insertion mutators, and an
Echidna-style `enhanceConstants` neighborhood expander.

It lives outside the core crate surface so downstream fuzzers can adapt the
same pattern to their own corpus and feedback loop.

## Non-goals

- No `proptest` integration — use `proptest`'s strategy macros if that's your harness; `RandomGenerator::generate(...)` plugs into anything that gives you an RNG.
- No `arbitrary` integration — same reason. You can write a one-liner `impl Arbitrary for MyWrapper` if you want it.
- No EVM, no revm, no source-AST literal collection — those are the consumer's job.
- No shrinking engine in core (the `shrink` module is a placeholder) — counterexample minimization is
  consumer-specific (foundry minimizes call sequences, Hypothesis minimizes
  byte streams).

## License

MIT OR Apache-2.0

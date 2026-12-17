# abi-fuzz

Minimal type-driven fuzzing primitives for Solidity ABIs.

The crate centers on two traits:

- `Generator` produces fresh `DynSolValue`s from `DynSolType`s.
- `Mutator` changes existing `DynSolValue`s while preserving their ABI type.

Built-in generators, mutators, dictionaries, and samplers are deliberately
small and composable so downstream fuzzers can choose their own biasing,
scheduling, corpus, and feedback strategy.

```toml
[dependencies]
abi-fuzz = "0.1"
```

```rust
use abi_fuzz::{Generator, generators::RandomGenerator};
use alloy_json_abi::Function;

let func = Function::parse("transfer(address,uint256)")?;
let mut rng = abi_fuzz::Runner::random();
let calldata = RandomGenerator::default().generate_calldata(&func, &mut rng);
```

## What's in the box

| Item | Purpose |
|---|---|
| `Catalog<I>` | Cache ABI input types and look up every function matching a selector. |
| `resources::Index<K, C>` | Look up calls that produce or consume a resource kind. |
| `resource_schema!` | Declare typed tables and enumerate resources defined by the input. |
| `trait Generator` | Produce a `DynSolValue` from a `DynSolType`. |
| `trait Mutator` | Mutate an existing `DynSolValue` in a type-preserving way. |
| `RandomGenerator` | Uniform, mixed, or dictionary-biased sampling over ABI type domains. |
| `EchidnaGenerator` | Echidna-style integer bucket sampling. |
| `ScheduledMutator` | Pick a uniformly random number of inner mutators per call (LibAFL `StdScheduledMutator`). |
| `RecursiveMutator` / `SpliceMutator` | Type-preserving value mutation and dictionary-backed subtree splicing. |
| `Dictionary` / `TokenSet` | Typed value dictionaries for generation and mutation bias. |
| `sampler::*` | Per-type sampling functions (`sample_uint`, `sample_bytes`, etc.) so you don't re-derive bit-width math when writing your own generator. |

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
// Custom generator: bias addresses toward a known set, defaults for everything else.
impl Generator for MyGen {
    fn generate(&mut self, ty: &DynSolType, rng: &mut dyn RngCore) -> DynSolValue {
        if matches!(ty, DynSolType::Address) {
            return DynSolValue::Address(self.known[rng.random_range(0..self.known.len())]);
        }
        abi_fuzz::sampler::sample(ty, 32, 32, rng, &mut |t, r| self.generate(t, r))
    }
}
```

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
- No full shrinking engine in core — counterexample minimization is
  consumer-specific (foundry minimizes call sequences, Hypothesis minimizes
  byte streams).

## License

MIT OR Apache-2.0

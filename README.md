# abi-fuzz

Generate Solidity calldata, mutate typed arguments and repair references across
call sequence edits. Your harness chooses the targets, executes calls and keeps
the corpus.

For background, see how other fuzzers
[generate, mutate and shrink inputs](docs/PRIMITIVES.md).

## Setup

Use Rust 1.88 or newer. Add Alloy to parse and encode the ABI in the snippets below.

```toml
[dependencies]
abi-fuzz = { git = "https://github.com/tempoxyz/abi-fuzz" }
alloy-dyn-abi = "1.5"
alloy-json-abi = "1.5"
alloy-primitives = "1.5"
```

## Generate a call

A `Call` resolves a function's argument types once. Generate each argument from
its type as one tuple and encode it with the four-byte selector. Keep one seeded
`Runner` per worker for reproducible draws.

```rust
use abi_fuzz::{Call, Runner, generators::RandomGenerator};
use alloy_json_abi::Function;

let transfer = Call::try_from(Function::parse("transfer(address,uint256)").unwrap()).unwrap();
let mut rng = Runner::seeded([7; 32]);
let args = transfer.generate_args(&mut RandomGenerator::default(), &mut rng);
let input = transfer.encode(&args).unwrap();
assert_eq!(input[..4], transfer.selector);
```

For many targets, build a `Catalog` once and use `matching` to look up candidate
functions. Resolve selector collisions against the call target in your harness.

## Reuse observed values

Feed decoded values into a `TokenSet` under their exact ABI types.
Decode calldata into its argument tuple. `Call::mutate_arg` picks an argument
and `SpliceMutator` replaces a randomly selected node with a value of the same
type. A dictionary miss leaves it unchanged.

```rust
use abi_fuzz::{Call, Runner, TokenSet, mutators::SpliceMutator};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_json_abi::Function;

let close = Call::try_from(Function::parse("close(uint64 id)").unwrap()).unwrap();
let input = close.encode(&DynSolValue::Tuple(vec![1u64.into()])).unwrap();
let mut known = TokenSet::new(Some(256));
assert!(known.insert(DynSolType::Uint(64), 7u64.into()));

let mut rng = Runner::seeded([7; 32]);
let mut args = close.decode(&input).unwrap();
assert!(close.mutate_arg(&mut SpliceMutator::new(&known), &mut args, &mut rng));
assert_eq!(args, DynSolValue::Tuple(vec![7u64.into()]));
```

Use `RecursiveMutator` to perturb existing values without a dictionary. Its
hook can take over values of chosen types at any depth, such as nested addresses.
For custom policies, see the [`Generator` example](src/lib.rs) and
[token storage and mutation example](examples/tokens.rs).

## Edit a call sequence

Use `mutators::seq::ListMutator` for weighted list mutations. Implement
[`SeqContext`](docs/SEQUENCES.md) to generate batches from earlier calls,
edit a vector in place and borrow donors on demand.
Pair `mutators::seq::ListEdit` with `mutators::IdRemap` when later
calls refer to IDs allocated earlier. A dictionary alone cannot tell an ID
from an amount.

In [dependencies.rs](examples/dependencies.rs), deleting the first `open()`
changes the second call's ID from 2 to 1. The harness repairs `close(2, 2)`
to `close(1, 2)`, preserving the amount.

1. Save outputs by original position, keeping a slot for each failed call.
2. Sample an edit with `ListEdit::delete`, `swap` or `repeat` and apply it in place.
3. Restore the initial state and start a fresh `IdRemap`. For each edited call
   at index `i`, use `edit.origin(i)` for both operations.
   - Before execution, pass `rewrite` a namespace per top-level uint reference
     and `None` for every other argument. Keep the calldata if it returns `None`.
   - After execution, call `record` for each original ID with its replayed value
     or `None` on failure. The latest copy of a repeated call wins.

IDs must be unique within a namespace, such as a contract and resource kind.
The example matches ABI names and types as a single-contract heuristic.
Leave ambiguous inputs unbound. A deleted producer leaves its references unchanged.

## Shrink a failing sequence

[`shrink::deletions`](src/shrink.rs) proposes contiguous cuts, from half the
sequence down to individual calls. For a cut `a..b`, replay the retained
positions `(0..a).chain(b..len)` with a fresh `IdRemap`. If the same failure
recurs, keep the repaired calls and their outputs and restart at the new length.
For calls grouped into blocks, [`shrink::block_deletions`](src/shrink.rs) first
proposes dropping whole blocks, then cuts within each block.
The [dependency example](examples/dependencies.rs) shows both mutation and shrinking.
Your harness sets the replay budget and decides which failures match.

## Try it locally

Run these commands from the repository root.

```sh
cargo run --example dependencies
cargo run --example tokens
cargo test
cargo doc --no-deps --open
```

## License

MIT OR Apache-2.0

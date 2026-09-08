# abi-fuzz

Generate and mutate Solidity ABI values as a Rust library or command-line tool.
The CLI accepts human-readable function signatures and argument syntax like
`cast calldata`, and prints full calldata: a four-byte selector followed by
ABI-encoded arguments.

## CLI

Install from a checkout:

```sh
cargo install --path . --features cli --locked
abi-fuzz --help
```

Generate one call, or a reproducible set of calls:

```sh
abi-fuzz generate 'transfer(address,uint256)'
abi-fuzz generate 'transfer(address,uint256)' --seed 42 --count 3
abi-fuzz generate 'submit((uint256,bool)[],bytes)' --seed 42 --max-array-len 4 --max-bytes-len 16
```

Mutate supplied arguments with the same type syntax used by cast:

```sh
abi-fuzz mutate 'transfer(address,uint256)' 0x0000000000000000000000000000000000000001 100 --seed 42
abi-fuzz mutate 'adjust(int256)' -1 --seed 42
abi-fuzz mutate 'submit((uint256,bool)[],bytes)' '[(1,true),(2,false)]' 0x1234 --seed 42
```

Or mutate existing calldata, including calls produced by cast:

```sh
calldata=$(cast calldata 'transfer(address,uint256)' 0x0000000000000000000000000000000000000001 100)
abi-fuzz mutate 'transfer(address,uint256)' --calldata "$calldata" --seed 42 --count 3

calldata=$(abi-fuzz generate 'transfer(address,uint256)' --seed 42)
cast decode-calldata 'transfer(address,uint256)' "$calldata"
```

Both commands emit one `0x`-prefixed hex value per line on stdout; errors go to
stderr with a nonzero exit status. No RPC connection or wallet is needed.
Signatures may include output types, e.g. `transfer(address,uint256)(bool)`;
only inputs are generated or mutated. Quote arrays and tuples so the shell
passes each argument intact. For strings beginning with `-`, put CLI options
before `--` and the string after it.

`--seed` reproduces output with the same arguments and version. Each `mutate`
output starts from the original input and attempts one top-level argument
mutation using `AbiMutator<RecursiveMutator<_>>`; it may leave the input
unchanged. `--calldata` requires the matching selector and a canonical ABI
encoding, and cannot be combined with positional argument values.

The generator defaults to at most 32 elements per dynamic array and 32 bytes
per `bytes` value or characters per string. These limits apply per value, not
to the total calldata size. Fixed arrays retain their declared lengths.

Run without installing using `cargo run --features cli -- generate 'f(uint256)'`.

## Rust library

CLI dependencies are optional; library users do not need the `cli` feature.

```toml
[dependencies]
abi-fuzz = { git = "https://github.com/tempoxyz/abi-fuzz" }
alloy-json-abi = "1.5"
rand = "0.9"
```

```rust
use abi_fuzz::{Generator, generators::RandomGenerator};
use alloy_json_abi::Function;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let function = Function::parse("transfer(address,uint256)")?;
    let mut rng = rand::rng();
    let calldata = RandomGenerator::default().generate_calldata(&function, &mut rng);
    println!("{calldata}");
    Ok(())
}
```

`Generator` produces `DynSolValue`s from `DynSolType`s; `Mutator` changes
existing values while preserving their ABI types. Compose them with the
provided implementations or implement either trait for your own strategy.

| API | Purpose |
|---|---|
| `generators::RandomGenerator` | Random, mixed, or dictionary-biased generation; used by the CLI. |
| `generators::EchidnaGenerator` | Echidna-inspired bucket weights; [output distributions differ](docs/ECHIDNA_SAMPLING.md). |
| `mutators::AbiMutator` | Mutate function arguments or encoded calldata. |
| `mutators::RecursiveMutator` / `SpliceMutator` | Recursive value mutation or dictionary-backed subtree replacement. |
| `mutators::ScheduledMutator` | Compose several mutators over a configurable number of rounds. |
| `Dictionary` / `TokenSet` | Supply typed values for generation and mutation. |
| `generators::sampler` | Per-type sampling functions for custom generators. |

The library does not execute contracts or manage coverage, corpora, call
sequences, or shrinking. Those belong to the consuming fuzzer.

## Examples and checks

```sh
cargo run --example calldata  # Generate, mutate, and decode a function call.
cargo run --example tokens    # Share a TokenSet between generation and splicing.
cargo test --features cli
cargo +nightly fmt --check
cargo +nightly clippy --features cli --all-targets
```

## License

MIT OR Apache-2.0

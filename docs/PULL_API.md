# Choosing a donor on demand

A donor is a second sequence borrowed from the corpus. Only `Splice` and
`Interleave` use one. If selecting a donor is expensive, pick the operation
first with `weighted_pick`, then pass it to `ListMutator::mutate_with`.
Calling `mutate` here would draw a second operation. This example uses `rand` 0.9.

```rust
use abi_fuzz::mutators::seq::{ListMutation, ListMutator, weighted_pick};
use rand::{Rng, RngCore, seq::IndexedRandom};
use std::convert::Infallible;

fn mutate(
    list: &ListMutator<'_>,
    input: &[u8],
    corpus: &[Vec<u8>],
    rng: &mut dyn RngCore,
) -> Option<Vec<u8>> {
    let &op = weighted_pick(list.weights, rng)?;
    let donor = match op {
        ListMutation::Splice | ListMutation::Interleave => corpus.choose(rng).map(Vec::as_slice),
        _ => None,
    };
    list.mutate_with::<_, Infallible>(
        op,
        input,
        donor,
        rng,
        |rng| Ok(rng.random()),
        |byte, _| {
            *byte ^= 1;
            Ok(())
        },
    )
    .expect("byte generation and mutation are infallible")
}

let list = ListMutator::new(&[(ListMutation::Interleave, 1)]);
let mut rng = abi_fuzz::Runner::seeded([7; 32]);
// Interleaving stops at the shorter sequence.
assert_eq!(mutate(&list, &[7, 7], &[vec![7]], &mut rng), Some(vec![7]));
```

A missing or empty donor falls back to the input. If you switch from eager
sampling, skipping a random draw changes subsequent results for the same seed.

## When generation depends on earlier calls

Suppose a fuzzer keeps `createToken() → A` and regenerates the next two calls.
If it generates `mint(A, 100)` first, the generator for `transfer(A, 50)` needs
to see that new mint. The original sequence might have minted a different token.

Today, the [sequence API](../src/mutators/seq.rs) passes only the RNG to the
generator. A callback can capture a resource pool and update it after each
prediction. If the harness learns IDs during execution, it can also
[repair references during replay](../examples/dependencies.rs).

## Proposed design

These three traits were tested in a separate prototype. The crate does not
export them.

| Trait | Responsibility | Benefit |
|---|---|---|
| `SeqContext` | Generate a batch or mutate one item using the edited prefix. | Both operations can borrow the same worker, RNG and resource state in turn. |
| `DonorPool` | Lend a sequence when a strategy requests one. | Local edits need no corpus. A strategy can defer fetching a donor while preserving index draws. |
| `SeqMutator` | Apply an edit to a caller-owned vector using a context. | Strategies can share edit mechanics while choosing their own operation order and result type. |

### Why one context?

Rust rejects two closures that both capture `&mut self` for the same
`mutate_with` call, even if only one runs. Today, callers can borrow disjoint
fields or dispatch the operation first. A single context lets the strategy
borrow the worker for one method call at a time.

- `fresh(prefix)` returns a batch. A single call fits in `[T; 1]`. A prerequisite
  and its consumer can arrive together in a `Vec<T>`. The next prefix includes
  the entire batch.
- `mutate_item(prefix, item)` borrows earlier items and the current item
  separately, so the harness can inspect history without cloning it.
- A harness can build its pool on first use and update it once per generated
  item. Across N items, rebuilding from every prefix would visit O(N²) items.
  Incremental updates need O(N) visits.

The harness still supplies block context and execution feedback. A prefix
cannot tell you whether a call reverted. A fuzzer that already tracks
resources incrementally gains a way to reuse that logic across strategies.

### What the prototype established

The prototype matched outputs and subsequent RNG draws for 8,704 list
mutations and 768 transaction edits, including multi-transaction replacements.

A separate check used [Foundry's sequence logic](https://github.com/foundry-rs/foundry/blob/7c6efbfae377f98f686a5b3d2d6fb56c927de1eb/crates/evm/fuzz/src/sequence.rs#L351-L401)
with mock transactions. Foundry draws two corpus indices and can select either
as the source. In a three-entry corpus, drawing just one index changed the
source for 42 of 128 seeds. Keeping both draws and deferring the unused lookup
preserved the selection.

Before making these traits public, measure allocation and throughput, check
whether the adapters simplify both integrations, and define batch limits and
what happens to host state when generation fails.

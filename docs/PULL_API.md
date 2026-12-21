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

For prefix and suffix replacement, the [sequence API](../src/mutators/seq.rs)
passes the RNG to a callback for each new item. The callback can capture a
resource pool and update it after each prediction. For IDs learned during
execution, see the [replay example](../examples/dependencies.rs).

The earlier draft proposed `DonorPool`, `FreshFactory`, `ItemMutator` and
`SeqMutator`. These traits never shipped. The draft passed two closures that
both borrowed the same worker mutably. Rust rejects those simultaneous borrows
even when only one callback runs. Borrow disjoint fields or select the operation
before borrowing the worker and call the relevant primitive directly.

One option for a future callback is to expose the already-edited prefix.
For example, the second replacement could see the first replacement. That
slice alone cannot tell a generator whether a call reverted or which block
context applied. Keep those decisions in the harness.

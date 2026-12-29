# Mutating a sequence with one worker

On a borrowed slice, `ListMutator::mutate` picks the operation. Use
`mutate_with` if you already chose one. On an owned vector,
`SeqMutator::mutate_sequence` lets one worker generate calls, mutate items
and supply random draws.

| Strategy | When to use it | Result |
|---|---|---|
| `Local` | You already chose an append, replacement or item index. No `Clone` bound. | `bool` |
| `ListMutator` | Pick a weighted edit, using the input itself for splices. | `Option<SeqEdit>` |
| `Corpus` | Borrow a second sequence only for splice or interleave. | `Option<SeqEdit>` |

## Generate from the edited prefix

`SeqContext::fresh` sees every earlier batch in the edit. Here the worker
reuses a preceding mint or generates one with the transfer. The example uses
`rand` 0.9.

```rust
use abi_fuzz::{Runner, mutators::seq::{
    Corpus, DonorPool, ListMutation, ListMutator, Local, SeqContext, SeqEdit, SeqMutator,
}};
use rand::{RngCore, seq::IndexedRandom};
use std::convert::Infallible;

#[derive(Clone, Debug, PartialEq)]
enum Call { Mint(u64), Transfer(u64) }

struct Worker(Runner);

impl SeqContext for Worker {
    type Item = Call;
    type Error = Infallible;
    type Batch = Vec<Call>;

    fn rng(&mut self) -> impl RngCore + '_ { &mut self.0 }

    fn max_batch_len(&self) -> usize { 2 }

    fn fresh(&mut self, prefix: &[Call]) -> Result<Vec<Call>, Infallible> {
        if let Some(Call::Mint(amount)) = prefix.last() {
            return Ok(vec![Call::Transfer(*amount)]);
        }
        let amount = self.0.next_u64();
        Ok(vec![Call::Mint(amount), Call::Transfer(amount)])
    }

    fn mutate_item(&mut self, prefix: &[Call], item: &mut Call) -> Result<bool, Infallible> {
        let (Some(Call::Mint(limit)), Call::Transfer(amount)) = (prefix.last(), item) else {
            return Ok(false);
        };
        *amount = *limit / 2;
        Ok(true)
    }
}

let mut worker = Worker(Runner::seeded([7; 32]));
let mut calls = vec![Call::Mint(100)];
assert!(Local::Append.mutate_sequence(&mut calls, &mut worker).unwrap());
assert!(Local::Item(1).mutate_sequence(&mut calls, &mut worker).unwrap());
assert_eq!(calls, [Call::Mint(100), Call::Transfer(50)]);

struct Archive(Vec<Vec<Call>>);

impl DonorPool<Call> for Archive {
    type Error = Infallible;

    fn pick(&mut self, rng: &mut dyn RngCore) -> Result<Option<&[Call]>, Infallible> {
        Ok(self.0.choose(rng).map(Vec::as_slice))
    }
}

let mut archive = Archive(vec![vec![Call::Mint(25)]]);
let mut strategy = Corpus {
    list: ListMutator::new(&[(ListMutation::Interleave, 1)]),
    donors: &mut archive,
};
assert_eq!(strategy.mutate_sequence(&mut calls, &mut worker), Ok(Some(SeqEdit::Interleave)));
assert_eq!(calls.len(), 1);
```

## Edit guarantees

- Prefix and suffix edits request one batch per original slot. Use `[T; 1]`
  for single items. Empty batches and batches above `max_batch_len()` skip the
  whole edit. The default is unlimited. Bound allocations in `fresh`.
- Skips return `false` or `None`, including zero repeats, interleaves without
  a donor and edits that reproduce the input by position. Use
  `SeqEdit::Structural(edit)` for [ID repair](../examples/dependencies.rs).
- Generation and lookup failures preserve input values. RNG draws and worker
  state persist. `mutate_item` must leave the item unchanged on `false` or error.
- Missing or empty donors make splice reuse the input. Preserve any preselected
  corpus indices and defer only the lookup to keep seeded runs reproducible.

Keep execution feedback and block context in the harness. Update resource
state per batch to avoid rescanning prefixes. Implement `SeqMutator` for
custom scheduling or crossover semantics.

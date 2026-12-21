# Mutating a sequence with one worker

Use `ListMutator::mutate` for independent callbacks over a borrowed slice.
If you already picked an operation, `mutate_with` avoids a second draw.
Use `SeqMutator::mutate_sequence` when you own the vector and need the same
worker for generation, item mutation and random draws.

| Strategy | When to use it | Result |
|---|---|---|
| `Local` | You already chose an append, replacement or item index. No `Clone` bound. | `bool` |
| `ListMutator` | Pick a weighted edit, using the input itself for crossovers. | `Option<SeqEdit>` |
| `Corpus` | Borrow a second sequence only for splice or interleave. | `Option<SeqEdit>` |

## Generate from the edited prefix

A `SeqContext` borrows the worker for one operation at a time. Each call to
`fresh` sees every earlier batch in the edit. Here a transfer needs a preceding
mint. The generator can return both together or reuse an earlier mint.
The example uses `rand` 0.9.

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

- Prefix and suffix edits call `fresh` once per original slot. Use `[T; 1]` for
  single items. An empty batch or one above `max_batch_len()` skips the whole
  edit. The default has no cap. Bound generation in the worker before allocating.
- Generation and lookup errors leave the input intact. RNG draws and worker
  state persist. Item mutation is in place, so leave the item unchanged on
  `false` or error. Rebuild or discard any speculative state after a failed edit.
- `false` and `None` mean skipped. A sampled zero-length replacement or zero
  repeats still returns `Some`. Use `SeqEdit::Structural(edit)` to
  [repair IDs during replay](../examples/dependencies.rs).
- A missing or empty donor falls back to the input. If your harness draws
  corpus indices up front, keep those draws and defer only the lookup.
  Implement `SeqMutator` for custom scheduling or crossover semantics.

The harness owns execution feedback and block context. For long replacements,
build resource state once and update it per batch. Rescanning every prefix
makes generation quadratic.

use abi_fuzz::{
    Runner,
    mutators::seq::{
        Corpus, DonorPool,
        ListMutation::{self, Delete, Interleave, Item, Prefix, Repeat, Splice, Suffix, Swap},
        ListMutator, Local, SeqContext, SeqEdit, SeqMutator, weighted_pick,
    },
};
use rand::{
    RngCore,
    distr::{Distribution, weighted::WeightedIndex},
};
use test_case::test_case;

const FAILING_POOL: Pool = Pool {
    calls: 0,
    donor: Err("lookup"),
};

struct Worker {
    rng: Runner,
    prefixes: Vec<Vec<usize>>,
    batches: std::vec::IntoIter<Result<Vec<usize>, &'static str>>,
}

impl Worker {
    fn new(seed: u8, batches: Vec<Result<Vec<usize>, &'static str>>) -> Self {
        Self {
            rng: Runner::seeded([seed; 32]),
            prefixes: Vec::new(),
            batches: batches.into_iter(),
        }
    }
}

impl SeqContext for Worker {
    type Item = usize;
    type Batch = Vec<usize>;
    type Error = &'static str;

    fn rng(&mut self) -> impl RngCore + '_ {
        &mut self.rng
    }

    fn max_batch_len(&self) -> usize {
        2
    }

    fn fresh(&mut self, prefix: &[usize]) -> Result<Self::Batch, Self::Error> {
        self.prefixes.push(prefix.to_vec());
        self.batches.next().expect("unexpected generation")
    }

    fn mutate_item(&mut self, prefix: &[usize], item: &mut usize) -> Result<bool, Self::Error> {
        let Some(&last) = prefix.last() else {
            return Ok(false);
        };
        *item += last;
        Ok(true)
    }
}

#[test]
fn local_edits_use_the_selected_prefix() {
    let mut worker = Worker::new(0, vec![Ok(vec![1, 2]), Ok(vec![3, 4]), Ok(vec![])]);
    let mut input = vec![];
    let mut apply = |mut edit: Local| edit.mutate_sequence(&mut input, &mut worker);
    assert_eq!(apply(Local::Item(0)), Ok(false));
    assert_eq!(apply(Local::Replace(0)), Ok(false));
    assert_eq!(apply(Local::Append), Ok(true));
    assert_eq!(apply(Local::Replace(1)), Ok(true));
    assert_eq!(apply(Local::Item(2)), Ok(true));
    assert_eq!(apply(Local::Replace(1)), Ok(false));
    assert_eq!(worker.prefixes, [vec![], vec![1], vec![1]]);
    assert_eq!(input, [1, 3, 7]);

    let mut single = vec![1];
    let mut list = ListMutator::new(&[(Item, 1)]);
    assert_eq!(list.mutate_sequence(&mut single, &mut worker), Ok(None));
    assert_eq!(single, [1]);
}

#[test]
fn replacements_see_complete_batches_and_commit_together() {
    for op in [Prefix, Suffix] {
        let weights = [(op, 1)];
        let mut list = ListMutator::new(&weights);
        let mut checked_failure = false;
        let original = vec![0, 1, 2, 3];
        for seed in 0..32 {
            let mut input = original.clone();
            let mut worker = Worker::new(seed, vec![Ok(vec![8, 9]); 4]);
            let Some(SeqEdit::Replace(range)) =
                list.mutate_sequence(&mut input, &mut worker).unwrap()
            else {
                panic!("expected a replacement");
            };
            let mut expected = original[..range.start].to_vec();
            assert_eq!(worker.prefixes.len(), range.len());
            for prefix in worker.prefixes {
                assert_eq!(prefix, expected);
                expected.extend([8, 9]);
            }
            expected.extend_from_slice(&original[range.end..]);
            assert_eq!(input, expected);
            assert!(!range.is_empty());

            let mut check_rollback = |batches: Vec<_>, expected| {
                let mut input = original.clone();
                let calls = batches.len();
                let mut worker = Worker::new(seed, batches);
                assert_eq!(list.mutate_sequence(&mut input, &mut worker), expected);
                assert_eq!(input, original);
                assert_eq!(worker.prefixes.len(), calls);
            };
            check_rollback(vec![Err("failed")], Err("failed"));
            check_rollback(vec![Ok(vec![])], Ok(None));
            if range.len() > 1 {
                check_rollback(vec![Ok(vec![5]), Err("failed")], Err("failed"));
                check_rollback(vec![Ok(vec![5, 6]), Err("failed")], Err("failed"));
                check_rollback(vec![Ok(vec![5]), Ok(vec![6, 7, 8])], Ok(None));
                checked_failure = true;
            }
        }
        assert!(checked_failure);
    }
}

struct Pool {
    calls: usize,
    donor: Result<Option<&'static [usize]>, &'static str>,
}

impl DonorPool<usize> for Pool {
    type Error = &'static str;

    fn pick(&mut self, _: &mut dyn RngCore) -> Result<Option<&[usize]>, Self::Error> {
        self.calls += 1;
        self.donor
    }
}

#[test]
fn splices_reach_the_last_item_of_both_sides() {
    let mut pool = Pool {
        calls: 0,
        donor: Ok(Some(&[7, 8, 9])),
    };
    let mut strategy = Corpus {
        list: ListMutator::new(&[(Splice, 1)]),
        donors: &mut pool,
    };
    let mut worker = Worker::new(0, vec![]);
    let (mut input_last, mut donor_last) = (false, false);
    for _ in 0..64 {
        let mut input = vec![1, 2, 3];
        let edit = strategy.mutate_sequence(&mut input, &mut worker);
        assert_eq!(edit, Ok(Some(SeqEdit::Splice)));
        let split = input
            .iter()
            .position(|&item| item >= 7)
            .unwrap_or(input.len());
        assert!(input[split..].iter().all(|&item| item >= 7), "{input:?}");
        for run in [&input[..split], &input[split..]] {
            assert!(
                run.windows(2).all(|pair| pair[1] == pair[0] + 1),
                "{input:?}"
            );
        }
        input_last |= input.contains(&3);
        donor_last |= input.last() == Some(&9);
    }
    assert!(input_last && donor_last);
}

#[test_case(Splice, None, &[1, 2] ; "self-splice")]
#[test_case(Interleave, Some(&[7, 8, 9]), &[1] ; "interleave with a longer donor")]
fn edits_that_reproduce_the_input_are_skipped(
    op: ListMutation,
    donor: Option<&'static [usize]>,
    original: &[usize],
) {
    let mut pool = Pool {
        calls: 0,
        donor: Ok(donor),
    };
    let weights = [(op, 1)];
    let mut strategy = Corpus {
        list: ListMutator::new(&weights),
        donors: &mut pool,
    };
    let mut worker = Worker::new(0, vec![]);
    let mut rng = Runner::seeded([0; 32]);
    let (mut skipped, mut slice_skipped) = (false, false);
    for _ in 0..64 {
        let mut input = original.to_vec();
        let edit = strategy.mutate_sequence(&mut input, &mut worker).unwrap();
        assert_eq!(edit.is_some(), input != original, "{input:?}");
        skipped |= edit.is_none();
        let slice_output = strategy
            .list
            .mutate_with::<_, ()>(
                op,
                original,
                donor,
                &mut rng,
                |_| unreachable!(),
                |_, _| unreachable!(),
            )
            .unwrap();
        assert_ne!(slice_output.as_deref(), Some(original));
        slice_skipped |= slice_output.is_none();
    }
    assert!(skipped && slice_skipped);
}

#[test]
fn structural_edits_retain_origins_without_a_lookup() {
    let mut pool = FAILING_POOL;
    let mut worker = Worker::new(0, vec![]);
    for op in [Delete, Swap, Repeat] {
        let mut input = vec![0, 1, 2, 3];
        let weights = [(op, 1)];
        let mut strategy = Corpus {
            list: ListMutator::new(&weights),
            donors: &mut pool,
        };
        let Some(SeqEdit::Structural(edit)) =
            strategy.mutate_sequence(&mut input, &mut worker).unwrap()
        else {
            panic!("expected structural metadata");
        };
        for (i, &value) in input.iter().enumerate() {
            assert_eq!(edit.origin(i), value);
        }
    }
    assert_eq!(pool.calls, 0);
}

#[test]
fn crossovers_propagate_lookup_errors_and_handle_missing_donors() {
    let mut worker = Worker::new(0, vec![]);
    for op in [Splice, Interleave] {
        let weights = [(op, 1)];
        let mut pool = FAILING_POOL;
        let mut strategy = Corpus {
            list: ListMutator::new(&weights),
            donors: &mut pool,
        };
        let mut input = vec![];
        assert_eq!(strategy.mutate_sequence(&mut input, &mut worker), Ok(None));
        input.extend([1, 2, 3]);
        assert_eq!(
            strategy.mutate_sequence(&mut input, &mut worker),
            Err("lookup")
        );
        assert_eq!(input, [1, 2, 3]);
        for donor in [None, Some(&[][..]), Some(&[9, 8][..])] {
            strategy.donors.donor = Ok(donor);
            let mut control = Runner::seeded([7; 32]);
            let mut worker = Worker::new(7, vec![]);
            let mut input = vec![1, 2, 3];
            let expected = strategy
                .list
                .mutate::<_, ()>(
                    &input,
                    donor,
                    &mut control,
                    |_| unreachable!(),
                    |_, _| unreachable!(),
                )
                .unwrap();
            let edit = strategy.mutate_sequence(&mut input, &mut worker).unwrap();
            let skipped = op == Interleave && donor.is_none_or(<[_]>::is_empty);
            assert!(matches!(
                (op, edit, skipped),
                (Splice, Some(SeqEdit::Splice), false)
                    | (Interleave, Some(SeqEdit::Interleave), false)
                    | (Interleave, None, true)
            ));
            assert_eq!(expected.is_none(), skipped);
            assert_eq!(input, expected.map_or(vec![1, 2, 3], |result| result.list));
            assert_eq!(worker.rng.next_u64(), control.next_u64());
        }
        assert_eq!(strategy.donors.calls, 4);
    }
}

#[test]
fn weighted_draws_match_rand_even_with_zero_weights_and_overflow() {
    let mut rng = Runner::seeded([9; 32]);
    let mut control = Runner::seeded([9; 32]);
    for weights in [
        &[][..],
        &[(0, 0)],
        &[(0, u32::MAX), (1, 1)],
        &[(0, 0), (1, 1), (2, 0), (3, 3)],
        &[(0, 1), (1, u32::MAX / 2)],
    ] {
        let dist = WeightedIndex::new(weights.iter().map(|(_, w)| w)).ok();
        for _ in 0..256 {
            let expected = dist.as_ref().map(|d| &weights[d.sample(&mut control)].0);
            assert_eq!(weighted_pick(weights, &mut rng), expected);
        }
        assert_eq!(rng.next_u64(), control.next_u64());
    }
}

use abi_fuzz::{
    Call, Runner,
    mutators::{
        IdRemap,
        seq::{ListEdit, ListMutation, ListMutator, delete_at, repeat_insert, swap_distinct},
    },
};
use alloy_dyn_abi::JsonAbiExt;
use alloy_json_abi::Function;
use alloy_primitives::U256;
use rand::{Rng, RngCore};

#[test]
fn edits_preserve_origins_and_seeded_draws() {
    let mut rng = Runner::seeded([17; 32]);
    let mut reference = Runner::seeded([17; 32]);
    assert_eq!(ListEdit::repeat(1, 0..0, &mut rng), None);
    assert_eq!(ListEdit::repeat(0, 1..2, &mut rng), None);
    for len in 0..2 {
        assert_eq!(ListEdit::delete(len, &mut rng), None);
        assert_eq!(ListEdit::swap(len, &mut rng), None);
    }
    assert_eq!(rng.next_u64(), reference.next_u64());

    for len in 1..32 {
        let original: Vec<_> = (0..len).collect();
        let check = |edit: ListEdit, expected: Vec<usize>| {
            let mut edited = original.clone();
            edit.apply(&mut edited);
            assert_eq!(edited, expected);
            assert_eq!(&edited[..edit.start()], &original[..edit.start()]);
            for (i, &source) in edited.iter().enumerate() {
                assert_eq!(edit.origin(i), source);
            }
        };
        for _ in 0..32 {
            if len > 1 {
                check(
                    ListEdit::delete(len, &mut rng).unwrap(),
                    delete_at(&original, 0..len, &mut reference),
                );
                assert_eq!(rng.next_u64(), reference.next_u64());
                check(
                    ListEdit::swap(len, &mut rng).unwrap(),
                    swap_distinct(&original, 0..len, &mut reference),
                );
                assert_eq!(rng.next_u64(), reference.next_u64());
            }
            let count = reference.random_range(0..5);
            let repeated = repeat_insert(&original, 0..len, count, &mut reference);
            assert_eq!(repeated.len(), len + count);
            let edit = ListEdit::repeat(len, 0..5, &mut rng);
            if count == 0 {
                assert_eq!(edit, None);
                assert_eq!(repeated, original);
            } else {
                check(edit.unwrap(), repeated);
            }
            assert_eq!(rng.next_u64(), reference.next_u64());
        }
    }
}

#[test]
fn zero_copies_keep_the_list_without_drawing_a_position() {
    let mut rng = Runner::seeded([8; 32]);
    let mut reference = Runner::seeded([8; 32]);
    let mut repeat = |range| {
        ListMutator::default()
            .with_repeat_count(range)
            .mutate_with::<_, ()>(
                ListMutation::Repeat,
                &[1, 2],
                None,
                &mut rng,
                |_| unreachable!(),
                |_, _| unreachable!(),
            )
            .unwrap()
    };
    assert_eq!(repeat(0..0), None);
    assert_eq!(repeat(0..1), Some(vec![1, 2]));
    assert_eq!(reference.random_range(0..1usize), 0);
    assert_eq!(rng.next_u64(), reference.next_u64());
}

#[test]
fn rewrites_only_bound_arguments_in_both_orders_without_cascading() {
    let f = Function::parse("consume(uint8,uint8,uint8,uint8,uint8)").unwrap();
    let input = |a: u8, b: u8| {
        f.abi_encode_input(&[a.into(), b.into(), 1u8.into(), 1u8.into(), 3u8.into()])
            .unwrap()
    };
    let mut ids = IdRemap::default();
    let one = U256::from(1);
    let two = U256::from(2);
    ids.record(2, "a", one, Some(two));
    ids.record(0, "a", two, Some(one));
    ids.record(1, "a", U256::from(3), Some(U256::from(256)));
    let call = Call::try_from(f.clone()).unwrap();
    let rewrite = |site| {
        ids.rewrite(
            site,
            &call,
            &input(1, 2),
            [Some("a"), Some("a"), Some("b"), None, Some("a")],
        )
    };
    assert_eq!(rewrite(0), None);
    assert_eq!(rewrite(1), Some(input(1, 1).into()));
    assert_eq!(rewrite(3), Some(input(2, 1).into()));
}

#[test]
fn repeat_replaces_or_clears_the_previous_binding() {
    let f = Function::parse("close(uint64)").unwrap();
    let input = |id: u64| f.abi_encode_input(&[id.into()]).unwrap();
    let call = Call::try_from(f.clone()).unwrap();
    let mut ids = IdRemap::default();
    let old = U256::from(1);
    ids.record(0, (), old, Some(U256::from(2)));
    ids.record(0, (), old, Some(U256::from(3)));
    assert_eq!(
        ids.rewrite(1, &call, &input(1), [Some(())]),
        Some(input(3).into())
    );
    ids.record(0, (), old, None);
    assert!(ids.is_empty());
    assert_eq!(ids.rewrite(1, &call, &input(1), [Some(())]), None);
    ids.record(0, (), old, Some(U256::from(2)));
    ids.record(0, (), old, Some(old));
    assert!(ids.is_empty());
}

#[test]
fn preserves_malformed_or_unrelated_calldata() {
    let f = Function::parse("close(uint8)").unwrap();
    let mut ids = IdRemap::default();
    ids.record(0, (), U256::from(1), Some(U256::from(2)));
    ids.record(0, (), U256::from(257), Some(U256::from(2)));
    let call = Call::try_from(f.clone()).unwrap();
    let rewrite = |bytes: &[u8]| ids.rewrite(1, &call, bytes, [Some(())]);
    let mut input = f.abi_encode_input(&[1u8.into()]).unwrap();
    assert_eq!(rewrite(&input[..3]), None);
    assert_eq!(rewrite(&input[..35]), None);
    input[34] = 1;
    assert_eq!(rewrite(&input), None);
    input[34] = 0;
    input.push(0xff);
    assert_eq!(rewrite(&input), None);
    input.pop();
    input[0] ^= 1;
    assert_eq!(rewrite(&input), None);
}

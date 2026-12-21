//! Replay a saved call sequence using observed return data from a single contract.

use abi_fuzz::mutators::{IdRemap, seq::ListEdit};
use alloy_dyn_abi::{DynSolValue, FunctionExt, JsonAbiExt};
use alloy_json_abi::{Function, Param};

// Heuristic for this single-contract trace. Skip unnamed parameters.
fn binding(param: &Param) -> Option<(&str, &str)> {
    (!param.name.is_empty()).then_some((&param.name, &param.ty))
}

fn main() -> alloy_dyn_abi::Result<()> {
    let open = Function::parse("open() returns (uint64 id)")?;
    let close = Function::parse("close(uint64 id, uint64 amount)")?;
    let output = |id: u64| open.abi_encode_output(&[id.into()]);
    let input = |id: u64| close.abi_encode_input(&[id.into(), 2u64.into()]);

    // Original trace: open() -> 1, open() -> 2, close(2, 2).
    let saved = [output(1)?, output(2)?];
    let mut calls = vec![
        open.abi_encode_input(&[])?,
        open.abi_encode_input(&[])?,
        input(2)?,
    ];
    let edit = ListEdit::Delete(0);
    edit.apply(&mut calls);

    // In a harness, execute the surviving open() and decode its actual return.
    let replayed = output(1)?;
    let mut ids = IdRemap::default();
    let producer = edit.origin(0);
    let old = open.abi_decode_output(&saved[producer])?;
    let new = open.abi_decode_output(&replayed)?;
    for ((param, old), new) in open.outputs.iter().zip(old).zip(new) {
        if let (Some(key), DynSolValue::Uint(id, _)) = (binding(param), old) {
            ids.record(producer, key, id, new.as_uint().map(|(value, _)| value));
        }
    }

    // Equal amounts stay untouched even when they have the same ABI type.
    let repaired = ids.rewrite(
        edit.origin(1),
        &close,
        &calls[1],
        close.inputs.iter().map(binding),
    );
    assert_eq!(repaired, Some(input(1)?.into()));
    Ok(())
}

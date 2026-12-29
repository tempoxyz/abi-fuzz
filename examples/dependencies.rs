//! Repair a reference while replaying a single-contract trace.
//! Run with `cargo run --example dependencies`.

use abi_fuzz::{
    Call, Runner,
    mutators::{IdRemap, seq::ListEdit},
    shrink::deletions,
};
use alloy_dyn_abi::{DynSolValue, FunctionExt, JsonAbiExt, Result};
use alloy_json_abi::{Function, Param};
use alloy_primitives::{Bytes, U256};

// This contract has one ID space. In a real harness, scope bindings by contract
// and resource kind. Leave ambiguous arguments unbound.
fn binding(param: &Param) -> Option<(&str, &str)> {
    (!param.name.is_empty()).then_some((&param.name, &param.ty))
}

fn main() -> Result<()> {
    let open = Call::try_from(Function::parse("open() returns (uint64 id)")?)?;
    let close = Call::try_from(Function::parse("close(uint64 id, uint64 amount)")?)?;
    let mut calls: Vec<(&Call<()>, Bytes)> = vec![
        (&open, open.encode(&DynSolValue::Tuple(vec![]))?),
        (&open, open.encode(&DynSolValue::Tuple(vec![]))?),
        (
            &close,
            close.encode(&DynSolValue::Tuple(vec![2u64.into(), 2u64.into()]))?,
        ),
    ];

    // Keep results indexed by original position, even for identical calls.
    let mut original = Contract::default();
    let mut saved = Vec::with_capacity(calls.len());
    for (call, input) in &calls {
        saved.push(original.execute(&call.function, input)?);
    }
    assert_eq!(original.closed, Some((U256::from(2), U256::from(2))));

    let mut rng = Runner::seeded([2; 32]);
    let edit = ListEdit::delete(calls.len(), &mut rng).expect("three calls");
    assert_eq!(edit, ListEdit::Delete(0));
    let mut edited = calls.clone();
    edit.apply(&mut edited);
    let mut replay = Contract::default();
    replay.run(&mut edited, (0..).map(|i| edit.origin(i)), &saved)?;
    assert_eq!(replay.closed, Some((U256::from(1), U256::from(2))));

    // The counterexample closes an existing ID with amount 2. Try each cut
    // from a fresh state, retaining repaired calldata only on reproduction.
    'shrink: loop {
        for cut in deletions(calls.len()) {
            let sites = (0..cut.start).chain(cut.end..calls.len());
            let mut candidate = sites.clone().map(|i| calls[i].clone()).collect::<Vec<_>>();
            let mut replay = Contract::default();
            let outputs = replay.run(&mut candidate, sites, &saved)?;
            if replay
                .closed
                .is_some_and(|(_, amount)| amount == U256::from(2))
            {
                calls = candidate;
                saved = outputs;
                continue 'shrink;
            }
        }
        break;
    }
    assert!(
        calls
            .iter()
            .map(|(_, input)| input)
            .eq(edited.iter().map(|(_, input)| input))
    );
    // The amount happens to equal the old ID and must stay unchanged.
    assert_eq!(
        calls[1].1,
        close.encode(&DynSolValue::Tuple(vec![1u64.into(), 2u64.into()]))?
    );
    Ok(())
}

// Stand-in for the executor. A failed close returns None, a successful one
// returns empty data, and each open allocates the next ID.
#[derive(Default)]
struct Contract {
    last_id: u64,
    closed: Option<(U256, U256)>,
}

impl Contract {
    fn run(
        &mut self,
        candidate: &mut [(&Call<()>, Bytes)],
        sites: impl Iterator<Item = usize>,
        saved: &[Option<Vec<u8>>],
    ) -> Result<Vec<Option<Vec<u8>>>> {
        let mut ids = IdRemap::default();
        let mut outputs = Vec::with_capacity(candidate.len());
        for (site, (call, input)) in sites.zip(candidate) {
            let func = &call.function;
            if let Some(repaired) = ids.rewrite(site, call, input, func.inputs.iter().map(binding))
            {
                *input = repaired;
            }
            let result = self.execute(func, input)?;
            if let Some(old) = &saved[site] {
                let old = func.abi_decode_output(old)?;
                let new = result
                    .as_deref()
                    .map(|data| func.abi_decode_output(data))
                    .transpose()?;
                for (j, (param, value)) in func.outputs.iter().zip(old).enumerate() {
                    if let (Some(key), DynSolValue::Uint(id, _)) = (binding(param), value) {
                        let replacement = new.as_ref().and_then(|values| values[j].as_uint());
                        ids.record(site, key, id, replacement.map(|(value, _)| value));
                    }
                }
            }
            outputs.push(result);
        }
        Ok(outputs)
    }

    fn execute(&mut self, func: &Function, calldata: &[u8]) -> Result<Option<Vec<u8>>> {
        let Some(data) = calldata.strip_prefix(func.selector().as_slice()) else {
            return Ok(None);
        };
        let args = func.abi_decode_input(data)?;
        if func.name == "open" {
            self.last_id += 1;
            return func.abi_encode_output(&[self.last_id.into()]).map(Some);
        }
        let [DynSolValue::Uint(id, _), DynSolValue::Uint(amount, _)] = args.as_slice() else {
            return Ok(None);
        };
        if id.is_zero() || *id > U256::from(self.last_id) {
            return Ok(None);
        }
        self.closed = Some((*id, *amount));
        Ok(Some(Vec::new()))
    }
}

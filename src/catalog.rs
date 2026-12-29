use alloy_dyn_abi::{DynSolType, DynSolValue, Error, Result, Specifier};
use alloy_json_abi::{Function, StateMutability};
use alloy_primitives::Bytes;
use std::collections::HashMap;

/// ABI functions grouped by selector, including collisions across interfaces.
#[derive(Debug)]
pub struct Catalog<I> {
    calls: Vec<Call<I>>,
    by_selector: HashMap<[u8; 4], Vec<usize>>,
}

impl<I> Catalog<I> {
    /// Preserve registration order. Returns an error for an invalid input type.
    pub fn new(functions: impl IntoIterator<Item = (I, Function)>) -> Result<Self> {
        Self::build(functions, false)
    }

    /// Like [`Self::new`], but stably group state-changing functions before reads.
    pub fn writes_first(functions: impl IntoIterator<Item = (I, Function)>) -> Result<Self> {
        Self::build(functions, true)
    }

    fn build(
        functions: impl IntoIterator<Item = (I, Function)>,
        writes_first: bool,
    ) -> Result<Self> {
        let mut calls = functions
            .into_iter()
            .map(|(interface, function)| Call::new(interface, function))
            .collect::<Result<Vec<_>>>()?;
        if writes_first {
            calls.sort_by_key(|call| call.view);
        }
        let mut by_selector: HashMap<_, Vec<_>> = HashMap::new();
        for (i, call) in calls.iter().enumerate() {
            by_selector.entry(call.selector).or_default().push(i);
        }
        Ok(Self { calls, by_selector })
    }

    /// All calls in catalog order.
    pub fn calls(&self) -> &[Call<I>] {
        &self.calls
    }

    /// All matches in catalog order, or none for short or unknown calldata.
    pub fn matching(&self, calldata: &[u8]) -> impl Iterator<Item = &Call<I>> + Clone {
        calldata
            .first_chunk::<4>()
            .and_then(|selector| self.by_selector.get(selector))
            .into_iter()
            .flatten()
            .map(|&i| &self.calls[i])
    }
}

/// One ABI function with its argument types resolved once for repeated decoding and encoding.
#[derive(Debug)]
pub struct Call<I> {
    /// Caller-defined interface identity.
    pub interface: I,
    /// ABI including parameter names and return types.
    pub function: Function,
    /// Four-byte function selector, not necessarily unique.
    pub selector: [u8; 4],
    /// True for view and pure functions.
    pub view: bool,
    params: DynSolType,
}

impl<I> Call<I> {
    /// Resolve the input types, keeping struct names. Returns an error for an invalid input type.
    pub fn new(interface: I, function: Function) -> Result<Self> {
        Ok(Self {
            interface,
            selector: function.selector().0,
            view: matches!(
                function.state_mutability,
                StateMutability::View | StateMutability::Pure
            ),
            params: DynSolType::Tuple(
                function
                    .inputs
                    .iter()
                    .map(Specifier::<DynSolType>::resolve)
                    .collect::<Result<_>>()?,
            ),
            function,
        })
    }

    /// The arguments' type: a tuple of the input types in ABI order.
    pub fn params(&self) -> &DynSolType {
        &self.params
    }

    /// Decode the arguments after the selector, which is not checked, ignoring trailing bytes.
    pub fn decode(&self, calldata: &[u8]) -> Result<DynSolValue> {
        let args = calldata
            .get(4..)
            .ok_or(Error::SolTypes(alloy_sol_types::Error::Overrun))?;
        self.params.abi_decode_sequence(args)
    }

    /// The selector followed by the ABI-encoded `args`.
    /// Returns a type mismatch unless `args` match [`Self::params`].
    pub fn encode(&self, args: &DynSolValue) -> Result<Bytes> {
        let encoded = self
            .params
            .matches(args)
            .then(|| args.abi_encode_sequence())
            .flatten()
            .ok_or_else(|| Error::TypeMismatch {
                expected: self.params.sol_type_name().into_owned(),
                actual: args.sol_type_name().unwrap_or_default().into_owned(),
            })?;
        Ok([self.selector.as_slice(), &encoded].concat().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Generator, Runner, generators::RandomGenerator};
    use alloy_dyn_abi::JsonAbiExt;
    use alloy_json_abi::InternalType;

    #[test]
    fn round_trips_struct_arguments() {
        let mut function = Function::parse("f((uint64 id, bytes data) s, uint8 x)").unwrap();
        function.inputs[0].internal_type = Some(InternalType::Struct {
            contract: None,
            ty: "S".into(),
        });
        let call = Call::new((), function).unwrap();
        let args = RandomGenerator::default().generate(call.params(), &mut Runner::seeded([1; 32]));
        assert!(
            matches!(&args.as_tuple().unwrap()[0], DynSolValue::CustomStruct { name, .. } if name == "S")
        );
        let calldata = call.encode(&args).unwrap();
        assert_eq!(
            calldata,
            call.function
                .abi_encode_input(args.as_tuple().unwrap())
                .unwrap()
        );
        assert_eq!(call.decode(&calldata), Ok(args));
    }

    #[test]
    fn rejects_short_calldata_and_mismatched_args() {
        let call = Call::new((), Function::parse("f(uint8)").unwrap()).unwrap();
        assert_eq!(
            call.decode(&[0; 3]),
            Err(Error::SolTypes(alloy_sol_types::Error::Overrun))
        );
        assert_eq!(
            call.encode(&DynSolValue::Tuple(vec![1u16.into()])),
            Err(Error::TypeMismatch {
                expected: "(uint8,)".into(),
                actual: "(uint16,)".into(),
            })
        );
    }
}

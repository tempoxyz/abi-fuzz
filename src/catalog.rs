use crate::{Generator, Mutator, conforms};
use alloy_dyn_abi::{DynSolType, DynSolValue, Error, Result};
use alloy_json_abi::{Function, StateMutability};
use alloy_primitives::{Bytes, Selector, hex};
use rand::{RngCore, seq::IteratorRandom};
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

/// A [`Call`] without an interface identity.
impl TryFrom<Function> for Call<()> {
    type Error = Error;

    fn try_from(function: Function) -> Result<Self> {
        Self::new((), function)
    }
}

impl<I> Call<I> {
    /// Resolve the input types. Returns an error for an invalid input type.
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
                    .map(|p| p.selector_type().parse())
                    .collect::<Result<_>>()?,
            ),
            function,
        })
    }

    /// The arguments' type: a tuple of the input types in ABI order, resolved from `function` once.
    pub fn params(&self) -> &DynSolType {
        &self.params
    }

    /// Generate each argument with `generator` from its own type, as one tuple.
    pub fn generate_args(
        &self,
        generator: &mut impl Generator,
        rng: &mut dyn RngCore,
    ) -> DynSolValue {
        let types = self.params.as_tuple().unwrap_or_default();
        DynSolValue::Tuple(types.iter().map(|ty| generator.generate(ty, rng)).collect())
    }

    /// Mutate one uniformly chosen argument of `args`, a value of [`Self::params`], with its type.
    /// Returns `false` if there are no arguments or `mutator` left the chosen one untouched.
    pub fn mutate_arg(
        &self,
        mutator: &mut impl Mutator,
        args: &mut DynSolValue,
        rng: &mut dyn RngCore,
    ) -> bool {
        let DynSolValue::Tuple(values) = args else {
            return false;
        };
        values
            .iter_mut()
            .zip(self.params.as_tuple().unwrap_or_default())
            .choose(rng)
            .is_some_and(|(value, ty)| mutator.mutate(ty, value, rng))
    }

    /// Decode the arguments after the selector, ignoring trailing bytes. Errors with
    /// `SelectorMismatch`, a decoding error, or `TypeCheckFail` when a value does not
    /// [`conform`](conforms).
    pub fn decode(&self, calldata: &[u8]) -> Result<DynSolValue> {
        let data =
            calldata
                .strip_prefix(&self.selector)
                .ok_or_else(|| Error::SelectorMismatch {
                    expected: self.selector.into(),
                    actual: Selector::right_padding_from(
                        &calldata[..calldata.len().min(self.selector.len())],
                    ),
                })?;
        let args = self.params.abi_decode_sequence(data)?;
        if !conforms(&self.params, &args) {
            return Err(Error::SolTypes(alloy_sol_types::Error::TypeCheckFail {
                expected_type: self.params.sol_type_name(),
                data: hex::encode(data),
            }));
        }
        Ok(args)
    }

    /// The selector followed by the ABI-encoded `args`.
    /// Returns a type mismatch unless `args` [`conform`](conforms) to [`Self::params`].
    pub fn encode(&self, args: &DynSolValue) -> Result<Bytes> {
        let encoded = conforms(&self.params, args)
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
    use crate::{
        Runner,
        generators::RandomGenerator,
        mutators::{NoHook, RecursiveMutator},
    };
    use alloy_dyn_abi::JsonAbiExt;
    use alloy_primitives::U256;
    use alloy_sol_types::Error::TypeCheckFail;

    #[test]
    fn round_trips_struct_arguments() {
        let function = Function::parse("f((uint64 id, bytes data) s, uint8 x)").unwrap();
        let call = Call::try_from(function).unwrap();
        let args = call.generate_args(
            &mut RandomGenerator::default(),
            &mut Runner::seeded([1; 32]),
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
    fn decode_checks_selector_and_conformance_and_ignores_trailing_bytes() {
        let call = Call::try_from(Function::parse("f(uint8)").unwrap()).unwrap();
        let args = DynSolValue::Tuple(vec![1u8.into()]);
        let mut calldata = call.encode(&args).unwrap().to_vec();
        let mismatch = |actual: &[u8]| Error::SelectorMismatch {
            expected: call.selector.into(),
            actual: Selector::right_padding_from(actual),
        };
        assert_eq!(call.decode(&calldata[..3]), Err(mismatch(&calldata[..3])));
        calldata.push(0xff);
        assert_eq!(call.decode(&calldata), Ok(args));
        calldata[34] = 1;
        assert_eq!(
            call.decode(&calldata),
            Err(Error::SolTypes(TypeCheckFail {
                expected_type: "(uint8,)".into(),
                data: hex::encode(&calldata[4..]),
            }))
        );
        calldata[0] ^= 1;
        assert_eq!(call.decode(&calldata), Err(mismatch(&calldata[..4])));
    }

    #[test]
    fn mutate_arg_is_false_without_arguments() {
        let call = Call::try_from(Function::parse("f()").unwrap()).unwrap();
        let mut mutator = RecursiveMutator::new(RandomGenerator::default(), NoHook);
        let mut args = DynSolValue::Tuple(vec![]);
        assert!(!call.mutate_arg(&mut mutator, &mut args, &mut Runner::seeded([1; 32])));
    }

    #[test]
    fn encode_rejects_nonconforming_args() {
        let call = Call::try_from(Function::parse("f(uint8)").unwrap()).unwrap();
        let mismatch = |actual: &str| {
            Err(Error::TypeMismatch {
                expected: "(uint8,)".into(),
                actual: actual.into(),
            })
        };
        assert_eq!(
            call.encode(&DynSolValue::Tuple(vec![1u16.into()])),
            mismatch("(uint16,)")
        );
        let dirty = DynSolValue::Tuple(vec![DynSolValue::Uint(U256::from(256), 8)]);
        assert_eq!(call.encode(&dirty), mismatch("(uint8,)"));
    }
}

# Benchmark notes

This repository does not currently ship benchmark harnesses. Historical local
measurements compared `RandomGenerator` against `proptest`'s
`DynSolValue::type_strategy` and showed the expected tradeoff:

- direct ABI sampling avoids `Strategy` / `ValueTree` allocation overhead;
- uniform numeric sampling has the same small-value blind spot in both systems;
- real Solidity fuzzers should layer boundary bias and dictionary feedback on
  top of the baseline generator.

Before publishing fresh numbers, add checked-in harnesses under `benches/` and
make the reproduction command part of this document.

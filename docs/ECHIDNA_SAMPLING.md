# Echidna sampling comparison

`EchidnaGenerator` uses weighted integer sampling inspired by Echidna's
`getRandomUint` / `getRandomInt` strategy. It matches the bucket selection
weights, but **does not produce the same distributions**.

This comparison checks abi-fuzz's integer samplers against
[Echidna's raw integer samplers at `0ea96cb`](https://github.com/crytic/echidna/blob/0ea96cb9529096fdda00a0076cb4d402bde998b4/lib/Echidna/ABI.hs#L167-L198).
It concerns the raw functions, before Echidna's ABI normalization, and assumes
uniform random input. Here `n` is a valid Solidity integer width (`8, 16, ..., 256`),
all intervals are inclusive, and `W` is a uniform 256-bit unsigned integer.

| Component | abi-fuzz | Echidna reference |
|---|---|---|
| Unsigned bucket weights | `2:16:2:1` | `2:16:2:1` |
| Unsigned small bucket | Uniform on `[0, min(1023, 2^n - 1)]` | Uniform on `[0, 1023]`; no width clamp in the raw sampler |
| Unsigned broad bucket | `W % (2^n - 4)`; modulo bias | Uniform on `[0, 2^n - 5]` |
| Unsigned near-max bucket | Uniform on `[2^n - 5, 2^n - 1]` | Same interval and conditional distribution |
| Unsigned power bucket | Exponent `e` uniform on `[min(20, n), n]`; remainder-based sampling on `[2^floor(e/2), 2^e - 1]` | Calls `getRandomPow(n - 5)`: exponent range `[20, n - 5]`, then uniform on `[2^floor(e/2), 2^e]` when that exponent range is ordered |
| Signed bucket weights | `1:9` | `1:9` |
| Signed near-zero bucket | Uniform magnitude `[0, 1023]` and independent random sign | Uniform on `[-1023, 1023]` |
| Signed full-range bucket | Uniform on `[-2^(n-1), 2^(n-1) - 1]` | Same interval and conditional distribution |

The reference's exponent bounds are reversed for `n = 8, 16, 24`; this comparison
does not assume how its random library handles those bounds. The differences at
`n >= 32` already disprove equivalence.

## Exact counterexamples

- **Signed near-zero probabilities:** conditional on selecting that bucket,
  abi-fuzz assigns `P(0) = 1/1024` and `P(k) = 1/2048` to each nonzero
  `k` in `[-1023, 1023]`. The reference assigns `1/2047` to every value.
  At `n = 16`, the other signed bucket is identical, so this also proves the
  complete signed distributions differ.
- **Power bounds at `n = 32`:** abi-fuzz chooses exponents from `[20, 32]`,
  whereas the reference chooses from `[20, 27]`. Even for a shared exponent,
  abi-fuzz excludes the upper endpoint `2^e` that the reference includes.
- **Modulo bias:** write `2^256 = qD + r`. Reducing `W` modulo `D` gives the
  first `r` residues `q + 1` preimages and the rest `q` preimages. For the
  unsigned broad bucket at `n = 8`, `D = 252` and `r = 16`, so it is not
  exactly uniform. The signed full-range bucket uses a power-of-two domain
  and does not have this bias.
- **Small widths:** abi-fuzz's unsigned small bucket stops at `255` for
  `uint8`, while the reference's raw small bucket stops at `1023`. The
  signed near-zero bucket in both raw samplers can exceed `int8` bounds;
  abi-fuzz wraps that result in `DynSolValue::Int` without narrowing it.

For composite types, abi-fuzz delegates to its fallback `RandomGenerator`;
nested integers therefore do not use these bucket weights.

This is a behavioral comparison, not a determination of implementation
provenance or licensing. The reference remains credited, and this documentation
does not assert that the implementation was independently developed.

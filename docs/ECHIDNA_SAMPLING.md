# Echidna sampling comparison

`EchidnaGenerator` uses weighted integer sampling inspired by Echidna's
`getRandomUint` / `getRandomInt` strategy. Bucket weights and uniform interval
sampling match the reference; small-width bounds are adjusted to keep every
generated integer representable in its declared ABI type.

This comparison checks abi-fuzz's integer samplers against
[Echidna's raw integer samplers at `0ea96cb`](https://github.com/crytic/echidna/blob/0ea96cb9529096fdda00a0076cb4d402bde998b4/lib/Echidna/ABI.hs#L167-L198).
That revision was also the current upstream `master` checked for this change.
This concerns the raw functions, before Echidna's ABI normalization, and assumes
uniform random input. Here `n` is a valid Solidity integer width (`8, 16, ..., 256`),
and all intervals are inclusive.

| Component | abi-fuzz | Echidna reference |
|---|---|---|
| Unsigned bucket weights | `2:16:2:1` | `2:16:2:1` |
| Unsigned small bucket | Uniform on `[0, min(1023, 2^n - 1)]` | Uniform on `[0, 1023]`; no width clamp in the raw sampler |
| Unsigned broad bucket | Uniform on `[0, 2^n - 5]` | Same interval and conditional distribution |
| Unsigned near-max bucket | Uniform on `[2^n - 5, 2^n - 1]` | Same interval and conditional distribution |
| Unsigned power bucket | Exponent `e` uniform on `[min(20, n - 5), n - 5]`, then uniform on `[2^floor(e/2), 2^e]` | Calls `getRandomPow(n - 5)`: exponent range `[20, n - 5]`, then the same inclusive value interval when that exponent range is ordered |
| Signed bucket weights | `1:9` | `1:9` |
| Signed near-zero bucket | Uniform on `[max(-1023, -2^(n-1)), min(1023, 2^(n-1) - 1)]` | Uniform on `[-1023, 1023]`; no width clamp in the raw sampler |
| Signed full-range bucket | Uniform on `[-2^(n-1), 2^(n-1) - 1]` | Same interval and conditional distribution |

For `n >= 32`, the raw unsigned distributions match the reference. At `n = 8,
16, 24`, abi-fuzz uses a single power exponent `n - 5`, avoiding the reference's
reversed exponent bounds without assuming how its random library handles them.
The unsigned small bucket is additionally clamped for `uint8`.

The raw signed distributions match for `n >= 16`. For `int8`, the near-zero
bucket is uniform on `[-128, 127]`, so both signed buckets cover the full valid
type range. For wider types, each near-zero value, including zero, has
conditional probability `1/2047`; there is no separate sign draw.

## Uniform sampling

Unsigned interval sampling masks a uniform 256-bit word to the smallest
power-of-two domain covering the required offsets, then rejects offsets beyond
the inclusive maximum. Every accepted offset has the same number of preimages,
and the acceptance probability exceeds one half. This removes the old modulo
bias without overflowing on full-width intervals. The `rand` dependency's
`unbiased` feature also ensures exact uniformity for native integer ranges,
including bucket and exponent selection.

## Upstream boundary fix

Echidna merged [PR #1348, "Fix `getRandomInt` boundaries"](https://github.com/crytic/echidna/pull/1348)
on February 7, 2025. It corrected the **full-range** bucket to
`[-2^(n-1), 2^(n-1) - 1]`. It did not clamp the near-zero bucket: the checked
upstream raw sampler still uses `[-1023, 1023]` for `int8`. abi-fuzz applies that
clamp locally and samples the interval directly, as the upstream sampler does,
instead of assigning zero two sign/magnitude preimages.

For composite types, abi-fuzz delegates to its fallback `RandomGenerator`;
nested integers therefore do not use these bucket weights.

This is a behavioral comparison, not a determination of implementation
provenance or licensing. The reference remains credited, and this documentation
does not assert that the implementation was independently developed.

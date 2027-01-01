# Guarantee card: `crates/huffman`

_Written by `scripts/cards.py` from the sources and the build's outputs; do not edit. `docs/trust.md` says what each claim rests on._

| | |
|---|---|
| Rule | `rattle_library`, proofs checked |
| Compiler | `rattle 178810e5606b0129` (the fingerprint the build records) |
| Target | `x86_64-linux` |
| Verdicts made | `tests_harness.verdict`, `tests_io_harness.verdict` (the test programs, which hold the whole crate) |
| Axioms | none: no verdict lists one (`*.verdict.axioms`) |
| Admitted or postulated | none in `src/`, `specs/` or `proofs/` |
| IO | `specs/Allows.antt`, proven by the build: `tests`: `unrestricted`; every other function: `no_more` |
| Tests | 2 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `next`

The child of `node` for `bit`.

Marks: `#[total]`

```
pub fn next(node: usize, bit: usize) -> usize
    requires { (node < 256) × (bit < 2) }
    ensures { result ≡ step_of node bit }
```

### `decode`

Decodes `src` into the start of `out`, which bounds the text.

Marks: `#[total]`

```
pub fn decode(src: &[u8], out: &mut [u8]) -> Decoded
    ensures complete {
        (n : ℕ) → result ≡ types.Decoded.Complete n
        → (n ≤ length out.old) × specs.IsCode src.now (take n out.new)
    }
    ensures only {
        (n : ℕ) → result ≡ types.Decoded.Complete n
        → (text : List ℕ) → specs.IsCode src.now text → text ≡ take n out.new
    }
    ensures too_long {
        result ≡ types.Decoded.TooLong
        → (text : List ℕ) → specs.IsCode src.now text → length out.old < length text
    }
    ensures invalid { result ≡ types.Decoded.Invalid → (text : List ℕ) → ¬ specs.IsCode src.now text }
```

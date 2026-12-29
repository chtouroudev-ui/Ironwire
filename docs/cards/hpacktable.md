# Guarantee card: `crates/hpacktable`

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
| Tests | 1 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `static_name`

The name of field `i`.

Marks: `#[total]`

```
pub fn static_name(i: usize) -> &'static [u8]
    requires { (1 ≤ i) × (i ≤ 61) }
    ensures { result.now ≡ specs.static_name i }
```

### `static_value`

The value of field `i`, empty if the table gives it only a name.

Marks: `#[total]`

```
pub fn static_value(i: usize) -> &'static [u8]
    requires { (1 ≤ i) × (i ≤ 61) }
    ensures { result.now ≡ specs.static_value i }
```

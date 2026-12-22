# Guarantee card: `crates/paths`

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

### `name_byte`

Marks: `#[total]`

```
pub fn name_byte(c: u8) -> bool
    ensures { result ≡ specs.name_byte c }
```

### `step`

Marks: `#[total]`

```
pub fn step(st: usize, c: u8) -> usize
    ensures { result ≡ specs.step st c }
```

### `safe`

Whether `path` may name a file under a folder: see `specs/Lib.antt`.

Marks: `#[total]`

```
pub fn safe(path: &[u8]) -> bool
    ensures { result ≡ specs.safe path.now }
```

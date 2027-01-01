# Guarantee card: `crates/h2conn`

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
| Tests | 3 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `start`

A connection where nothing came yet.

Marks: `#[total]`

```
pub fn start(limits: Limits) -> Conn
    ensures { result ≡ specs.start limits }
```

### `step`

What to do when `event` happens.

Marks: `#[total]`

```
pub fn step(limits: Limits, conn: Conn, event: Event) -> Step
    ensures { result ≡ specs.step limits conn event }
```

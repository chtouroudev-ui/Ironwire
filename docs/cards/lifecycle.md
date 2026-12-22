# Guarantee card: `crates/lifecycle`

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

### `last`

Whether the request after `n` answered ones is the last allowed.

Marks: `#[total]`

```
pub fn last(n: usize) -> bool
    ensures { result ≡ specs.last n }
```

### `action`

What to do on `e`, in phase `p`, after `n` answered requests.

Marks: `#[total]`

```
pub fn action(p: Phase, n: usize, e: Event) -> Action
    ensures { result ≡ specs.action p n e }
```

### `next`

The phase after `e`.

Marks: `#[total]`

```
pub fn next(p: Phase, n: usize, e: Event) -> Phase
    ensures { result ≡ specs.next p n e }
```

### `served`

How many requests are answered after `e`. Never more than `MAX_REQUESTS`, for a connection that starts open with none (see `served-bound` in `proofs/Rules.antt`).

Marks: `#[total]`

```
pub fn served(p: Phase, n: usize, e: Event) -> usize
    requires { n < 1000 }
    ensures { result ≡ specs.served p n e }
```

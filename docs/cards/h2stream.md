# Guarantee card: `crates/h2stream`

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

### `receive`

What to do when the client sends `frame` on a stream in `state`.

Marks: `#[total]`

```
pub fn receive(state: State, frame: Frame) -> Heard
    ensures { result ≡ specs.receive state frame }
```

### `send`

The state after the server sends `frame`, or `None` if it must not send it.

Marks: `#[total]`

```
pub fn send(state: State, frame: Frame) -> Option<State>
    ensures { result ≡ specs.send state frame }
```

### `is_active`

Whether the stream counts for SETTINGS_MAX_CONCURRENT_STREAMS (section 5.1.2).

Marks: `#[total]`

```
pub fn is_active(state: State) -> bool
    ensures { result ≡ specs.is_active state }
```

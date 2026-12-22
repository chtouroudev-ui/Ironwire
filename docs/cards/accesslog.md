# Guarantee card: `crates/accesslog`

_Written by `scripts/cards.py` from the sources and the build's outputs; do not edit. `docs/trust.md` says what each claim rests on._

| | |
|---|---|
| Rule | `rattle_library`, proofs checked |
| Compiler | `rattle 178810e5606b0129` (the fingerprint the build records) |
| Target | `x86_64-linux` |
| Verdicts made | `tests_harness.verdict`, `tests_io_harness.verdict` (the test programs, which hold the whole crate) |
| Axioms | none: no verdict lists one (`*.verdict.axioms`) |
| Admitted or postulated | none in `src/`, `specs/` or `proofs/` |
| IO | `specs/Allows.antt`, proven by the build: `push_escaped`: `allocations`; `push_line`: `allocations`; `tests`: `unrestricted`; every other function: `no_more` |
| Tests | 2 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `plain`

Whether `c` is written as it is.

Marks: `#[total]`

```
pub fn plain(c: u8) -> bool
    ensures { result ≡ specs.plain c }
```

### `hex`

The lowercase hex digit of `n` (below 16).

Marks: `#[total]`

```
pub fn hex(n: u8) -> u8
    requires { n < 16 }
    ensures { result ≡ specs.hex n }
```

### `push_escaped`

Appends `bytes` to `out`, escaped.

```
pub fn push_escaped(out: &mut Vec<u8>, bytes: &[u8])
    ensures { out.new ≡ out.old ++ specs.escape bytes.now }
```

### `push_line`

Appends one access log line: `ID METHOD "PATH" STATUS BYTES` and LF, method and path escaped.

```
pub fn push_line(out: &mut Vec<u8>, id: &[u8], method: &[u8], path: &[u8], status: u16, bytes: usize)
```

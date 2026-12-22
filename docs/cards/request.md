# Guarantee card: `crates/request`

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
| Tests | 22 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `parse_head`

Reads a request head at the start of `buf`.

Marks: `#[total]`

```
pub fn parse_head(buf: &[u8]) -> Head
    ensures { result ≡ specs.parse_head buf.now }
    ensures in_bounds {
        (m t : ℕ) (v : _) (n e : ℕ)
        → result ≡ types.Head.Complete m t v n e → (m + t + 12 ≤ e) × (e ≤ length buf.now)
    }
    ensures settled {
        ¬ (specs.parse_head buf.now ≡ types.Head.Partial)
        → (more : List ℕ) → specs.parse_head (buf.now ++ more) ≡ specs.parse_head buf.now
    }
```

### `parse_request`

Reads a whole request, head and body, at the start of `buf`.

Marks: `#[total]`

```
pub fn parse_request(buf: &[u8]) -> Request
    ensures { result ≡ specs.parse_request buf.now }
    ensures in_bounds {
        (e : ℕ) (k : _) (end : ℕ) → result ≡ types.Request.Complete e k end → (e ≤ end) × (end ≤ length buf.now)
    }
```

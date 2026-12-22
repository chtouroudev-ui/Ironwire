# Guarantee card: `crates/request_line`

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
| Tests | 38 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `is_tchar`

Whether `b` is a `tchar`, a byte allowed in a method token.

Marks: `#[total]`

```
pub fn is_tchar(b: u8) -> bool
    ensures { result ≡ specs.is_tchar b }
```

### `parse_method`

Reads the method at the start of `buf`.

Marks: `#[total]`

```
pub fn parse_method(buf: &[u8]) -> Piece
    ensures { result ≡ specs.parse_method buf.now }
    ensures in_bounds { (n : ℕ) → result ≡ types.Piece.Complete n → n < length buf.now }
```

### `is_target_byte`

Whether `b` may appear in a request target: a visible ASCII character.

Marks: `#[total]`

```
pub fn is_target_byte(b: u8) -> bool
    ensures { result ≡ specs.is_target_byte b }
```

### `parse_target`

Reads the request target at the start of `buf`, which is the first byte after the method's space.

Marks: `#[total]`

```
pub fn parse_target(buf: &[u8]) -> Piece
    ensures { result ≡ specs.parse_target buf.now }
    ensures in_bounds { (n : ℕ) → result ≡ types.Piece.Complete n → n < length buf.now }
```

### `against`

Compares the start of `buf` with `pat`.

Marks: `#[total]`

```
pub fn against(pat: &[u8], buf: &[u8]) -> Match
    ensures { result ≡ specs.against pat.now buf.now }
    ensures in_bounds { result ≡ types.Match.Matched → length pat.now ≤ length buf.now }
```

### `parse_version`

Reads the version and the line's CRLF at the start of `buf`, which is the first byte after the target's space.

Marks: `#[total]`

```
pub fn parse_version(buf: &[u8]) -> Ending
    ensures { result ≡ specs.parse_version buf.now }
    ensures in_bounds { (v : types.Version) → result ≡ types.Ending.Complete v → 10 ≤ length buf.now }
```

### `parse_unlimited`

Reads the request line at the start of `buf`, with no length limit.

Marks: `#[total]`

```
pub fn parse_unlimited(buf: &[u8]) -> Line
    ensures { result ≡ specs.parse_unlimited buf.now }
    ensures in_bounds {
        (m t : ℕ) (v : types.Version) → result ≡ types.Line.Complete m t v → m + t + 12 ≤ length buf.now
    }
```

### `parse_request_line`

Reads the request line at the start of `buf`. A line longer than `MAX_LINE` bytes, CRLF included, is `Invalid(TooLong)`.

Marks: `#[total]`

```
pub fn parse_request_line(buf: &[u8]) -> Line
    ensures { result ≡ specs.parse_request_line buf.now }
    ensures in_bounds {
        (m t : ℕ) (v : types.Version) → result ≡ types.Line.Complete m t v → m + t + 12 ≤ length buf.now
    }
    ensures settled {
        ¬ (specs.parse_request_line buf.now ≡ types.Line.Partial)
        → (more : List ℕ) → specs.parse_request_line (buf.now ++ more) ≡ specs.parse_request_line buf.now
    }
    ensures can_finish {
        specs.parse_request_line buf.now ≡ types.Line.Partial
        → (more : List ℕ) × (m t : ℕ) × (v : types.Version)
          × (specs.parse_unlimited (buf.now ++ more) ≡ types.Line.Complete m t v)
    }
```

### `path_len`

The length of the path in a request target: the bytes before the first `?`, or the whole target if it has none. The query is what follows the `?`.

Marks: `#[total]`

```
pub fn path_len(target: &[u8]) -> usize
    ensures { result ≡ specs.path_len target.now }
    ensures in_bounds { result ≤ length target.now }
```

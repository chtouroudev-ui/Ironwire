# Guarantee card: `crates/body`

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
| Tests | 10 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `parse_length`

Reads a `Content-Length` value, as `parse_field` returns it (without the spaces around it).

Marks: `#[total]`

```
pub fn parse_length(value: &[u8]) -> Length
    ensures { result ≡ specs.parse_length value.now }
    ensures in_bounds { (n : ℕ) → result ≡ types.Length.Valid n → n ≤ 999999999999999999 }
```

### `lower`

`b` with ASCII letters in lower case.

Marks: `#[total]`

```
pub fn lower(b: u8) -> u8
    ensures { result ≡ specs.lower b }
```

### `same_ci`

Whether `buf` is `pat`, ignoring case. `pat` must be in lower case.

Marks: `#[total]`

```
pub fn same_ci(pat: &[u8], buf: &[u8]) -> bool
    ensures { result ≡ specs.same_ci pat.now buf.now }
```

### `add_field`

What one more field changes in the framing found so far.

Marks: `#[total]`

```
pub fn add_field(acc: Framing, name: &[u8], value: &[u8]) -> Framing
    ensures { result ≡ specs.add_field acc name.now value.now }
```

### `framing`

How the body is framed, from a header block and its number of fields, as `parse_block` returns them: `Complete(count, _)` for `block`.

Marks: `#[total]`

```
pub fn framing(block: &[u8], count: usize) -> Framing
    ensures { result ≡ specs.framing block.now count }
    ensures only_one_length {
        (n : ℕ) → specs.framing block.now count ≡ types.Framing.Sized n
        → (specs.count_named specs.content_length count block.now ≡ 1)
          × (specs.count_named specs.transfer_encoding count block.now ≡ 0)
    }
    ensures only_chunked {
        specs.framing block.now count ≡ types.Framing.Chunked
        → (specs.count_named specs.transfer_encoding count block.now ≡ 1)
          × (specs.count_named specs.content_length count block.now ≡ 0)
    }
```

### `is_hex`

Whether `b` is a hexadecimal digit.

Marks: `#[total]`

```
pub fn is_hex(b: u8) -> bool
    ensures { result ≡ specs.is_hex b }
```

### `hex_value`

The value of a hexadecimal digit.

Marks: `#[total]`

```
pub fn hex_value(b: u8) -> u8
    requires { specs.is_hex b ≡ true }
    ensures { result ≡ specs.hex_value b }
    ensures small { result < 16 }
```

### `ext_byte`

Whether a chunk extension may hold `b`: VCHAR, SP or HTAB.

Marks: `#[total]`

```
pub fn ext_byte(b: u8) -> bool
    ensures { result ≡ specs.ext_byte b }
```

### `chunk_size`

Reads a chunk-size line at the start of `buf`; an extension after the size is checked, then ignored (RFC 9112, section 7.1.1).

Marks: `#[total]`

```
pub fn chunk_size(buf: &[u8]) -> Size
    ensures { result ≡ specs.chunk_size buf.now }
    ensures in_bounds { (n h : ℕ) → result ≡ types.Size.Complete n h → (3 ≤ h) × (h ≤ length buf.now) }
```

### `parse_chunked`

Reads a chunked body at the start of `buf`.

Marks: `#[total]`

```
pub fn parse_chunked(buf: &[u8]) -> Body
    ensures { result ≡ specs.parse_chunked buf.now }
    ensures in_bounds { (t e : ℕ) → result ≡ types.Body.Complete t e → (t ≤ e) × (e ≤ length buf.now) }
```

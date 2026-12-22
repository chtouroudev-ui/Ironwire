# Guarantee card: `crates/headers`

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
| Tests | 14 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `is_tchar`

Whether `b` is a `tchar`, a byte allowed in a field name.

Marks: `#[total]`

```
pub fn is_tchar(b: u8) -> bool
    ensures { result ≡ specs.is_tchar b }
```

### `parse_name`

Reads the field name at the start of `buf`, up to its `:`.

Marks: `#[total]`

```
pub fn parse_name(buf: &[u8]) -> Name
    ensures { result ≡ specs.parse_name buf.now }
    ensures in_bounds { (n : ℕ) → result ≡ types.Name.Complete n → n < length buf.now }
```

### `is_ows`

Whether `b` is optional whitespace: a space or a horizontal tab.

Marks: `#[total]`

```
pub fn is_ows(b: u8) -> bool
    ensures { result ≡ specs.is_ows b }
```

### `ows_len`

The number of spaces and tabs at the start of `buf`.

Marks: `#[total]`

```
pub fn ows_len(buf: &[u8]) -> usize
    ensures { result ≡ specs.ows_len buf.now }
    ensures in_bounds { result ≤ length buf.now }
```

### `is_field_vchar`

Whether `b` may appear inside a field value: a visible ASCII character or any byte from 0x80 (obs-text).

Marks: `#[total]`

```
pub fn is_field_vchar(b: u8) -> bool
    ensures { result ≡ specs.is_field_vchar b }
```

### `vchar_count`

The number of field-vchars at the start of `buf`, one byte at a time.

Marks: `#[total]`

```
pub fn vchar_count(buf: &[u8]) -> usize
    ensures { result ≡ specs.vchar_run buf.now }
    ensures in_bounds { result ≤ length buf.now }
```

### `vchar_run`

The number of field-vchars at the start of `buf`, 16 bytes at a time while 16 are left. A byte is not a field-vchar if it is below 33 or is 127 (DEL): one comparison of each kind covers 16 bytes.

Marks: `#[total]`

```
pub fn vchar_run(buf: &[u8]) -> usize
    ensures { result ≡ specs.vchar_run buf.now }
    ensures in_bounds { result ≤ length buf.now }
```

### `parse_value`

Reads a field value and its CRLF at the start of `buf`, which is the first byte after the spaces that follow the `:`.

Marks: `#[total]`

```
pub fn parse_value(buf: &[u8]) -> Value
    ensures { result ≡ specs.parse_value buf.now }
    ensures in_bounds { (v e : ℕ) → result ≡ types.Value.Complete v e → (v + 2 ≤ e) × (e ≤ length buf.now) }
```

### `parse_field`

Reads one field line at the start of `buf`.

Marks: `#[total]`

```
pub fn parse_field(buf: &[u8]) -> Field
    ensures { result ≡ specs.parse_field buf.now }
    ensures in_bounds {
        (m s v e : ℕ) → result ≡ types.Field.Complete m s v e
        → (m < s) × (s + v + 2 ≤ e) × (e ≤ length buf.now)
    }
```

### `crlf_start`

Whether `buf` starts with the CRLF of the empty line that ends a block.

Marks: `#[total]`

```
pub fn crlf_start(buf: &[u8]) -> End
    ensures { result ≡ specs.crlf_start buf.now }
    ensures in_bounds { result ≡ types.End.Found → 2 ≤ length buf.now }
```

### `parse_block_unlimited`

Reads a header block at the start of `buf`, with no size limit.

Marks: `#[total]`

```
pub fn parse_block_unlimited(buf: &[u8]) -> Block
    ensures { result ≡ specs.parse_block_unlimited buf.now }
    ensures in_bounds { (n e : ℕ) → result ≡ types.Block.Complete n e → (n ≤ 100) × (e ≤ length buf.now) }
```

### `parse_block`

Reads a header block at the start of `buf`. A block longer than `MAX_BLOCK` bytes is `Invalid(TooLong)`.

Marks: `#[total]`

```
pub fn parse_block(buf: &[u8]) -> Block
    ensures { result ≡ specs.parse_block buf.now }
    ensures in_bounds { (n e : ℕ) → result ≡ types.Block.Complete n e → (n ≤ 100) × (e ≤ length buf.now) }
    ensures settled {
        ¬ (specs.parse_block buf.now ≡ types.Block.Partial)
        → (more : List ℕ) → specs.parse_block (buf.now ++ more) ≡ specs.parse_block buf.now
    }
```

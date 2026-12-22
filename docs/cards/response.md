# Guarantee card: `crates/response`

_Written by `scripts/cards.py` from the sources and the build's outputs; do not edit. `docs/trust.md` says what each claim rests on._

| | |
|---|---|
| Rule | `rattle_library`, proofs checked |
| Compiler | `rattle 178810e5606b0129` (the fingerprint the build records) |
| Target | `x86_64-linux` |
| Verdicts made | `tests_harness.verdict`, `tests_io_harness.verdict` (the test programs, which hold the whole crate) |
| Axioms | none: no verdict lists one (`*.verdict.axioms`) |
| Admitted or postulated | none in `src/`, `specs/` or `proofs/` |
| IO | `specs/Allows.antt`, proven by the build: `push_all`: `allocations`; `push_content_length`: `allocations`; `push_decimal`: `allocations`; `push_field`: `allocations`; `push_status`: `allocations`; `tests`: `unrestricted`; every other function: `no_more` |
| Tests | 9 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `all_tchar`

Whether every byte of `buf` is a tchar.

Marks: `#[total]`

```
pub fn all_tchar(buf: &[u8]) -> bool
    ensures { result ≡ specs.all_tchar buf.now }
```

### `all_value`

Whether every byte of `buf` may be in a field value.

Marks: `#[total]`

```
pub fn all_value(buf: &[u8]) -> bool
    ensures { result ≡ specs.all_value buf.now }
```

### `starts_vchar`

Whether the first byte of `buf`, if any, is a field-vchar.

Marks: `#[total]`

```
pub fn starts_vchar(buf: &[u8]) -> bool
    ensures { result ≡ specs.starts_vchar buf.now }
```

### `ends_vchar`

Whether the last byte of `buf`, if any, is a field-vchar.

Marks: `#[total]`

```
pub fn ends_vchar(buf: &[u8]) -> bool
    ensures { result ≡ specs.ends_vchar buf.now }
```

### `field_ok`

Whether the field `name: value` may be written.

Marks: `#[total]`

```
pub fn field_ok(name: &[u8], value: &[u8]) -> bool
    ensures { result ≡ specs.field_ok name.now value.now }
```

### `push_all`

Appends `bytes` to `out`.

```
pub fn push_all(out: &mut Vec<u8>, bytes: &[u8])
    ensures { out.new ≡ out.old ++ bytes.now }
```

### `push_field`

Appends the field line `name: value` and its CRLF to `out`, if `field_ok` allows it; otherwise leaves `out` as it was and returns false.

```
pub fn push_field(out: &mut Vec<u8>, name: &[u8], value: &[u8]) -> bool
    ensures { result ≡ specs.field_ok name.now value.now }
    ensures written { out.new ≡ cond result (out.old ++ specs.encode_field name.now value.now) out.old }
```

### `push_status`

Appends the status line `HTTP/1.1 <code> <reason>` and its CRLF to `out`, if the code is from 100 to 599 and the reason holds only bytes a field value may hold; otherwise leaves `out` as it was and returns false.

```
pub fn push_status(out: &mut Vec<u8>, code: u16, reason: &[u8]) -> bool
    ensures { result ≡ specs.status_ok code reason.now }
    ensures written { out.new ≡ cond result (out.old ++ specs.encode_status code reason.now) out.old }
```

### `push_decimal`

Appends `n` in decimal to `out`.

```
pub fn push_decimal(out: &mut Vec<u8>, n: usize)
    ensures { out.new ≡ out.old ++ specs.decimal n }
```

### `push_content_length`

Appends the field line `Content-Length: <n>` and its CRLF to `out`.

```
pub fn push_content_length(out: &mut Vec<u8>, n: usize)
    ensures { out.new ≡ out.old ++ specs.encode_length n }
```

### `put_all`

Writes `bytes` into `out` at `at`, if they fit.

Marks: `#[total]`

```
pub fn put_all(out: &mut [u8], at: usize, bytes: &[u8]) -> Option<usize>
    requires { at ≤ length out.old }
    ensures written {
        (k : ℕ) → result ≡ Some k
        → (k ≡ at + length bytes.now) × (k ≤ length out.old) × (take k out.new ≡ take at out.old ++ bytes.now)
    }
```

### `put_decimal`

Writes `n` in decimal into `out` at `at`, if it fits.

Marks: `#[total]`

```
pub fn put_decimal(out: &mut [u8], at: usize, n: usize) -> Option<usize>
    requires { at ≤ length out.old }
    ensures written {
        (k : ℕ) → result ≡ Some k
        → (k ≤ length out.old) × (take k out.new ≡ take at out.old ++ specs.decimal n)
    }
```

### `put_content_length`

Writes the field line `Content-Length: <n>` and its CRLF into `out` at `at`, if it fits.

Marks: `#[total]`

```
pub fn put_content_length(out: &mut [u8], at: usize, n: usize) -> Option<usize>
    requires { at ≤ length out.old }
    ensures written {
        (k : ℕ) → result ≡ Some k → (k ≤ length out.old) × (take k out.new ≡ take at out.old ++ specs.encode_length n)
    }
```

### `put_field`

Writes the field line `name: value` and its CRLF into `out` at `at`, if `field_ok` allows it and it fits.

Marks: `#[total]`

```
pub fn put_field(out: &mut [u8], at: usize, name: &[u8], value: &[u8]) -> Option<usize>
    requires { at ≤ length out.old }
    ensures written {
        (k : ℕ) → result ≡ Some k
        → (specs.field_ok name.now value.now ≡ true) × (k ≤ length out.old)
          × (take k out.new ≡ take at out.old ++ specs.encode_field name.now value.now)
    }
```

### `put_status`

Writes the status line `HTTP/1.1 <code> <reason>` and its CRLF into `out` at `at`, if `push_status` would write it and it fits.

Marks: `#[total]`

```
pub fn put_status(out: &mut [u8], at: usize, code: u16, reason: &[u8]) -> Option<usize>
    requires { at ≤ length out.old }
    ensures written {
        (k : ℕ) → result ≡ Some k
        → (specs.status_ok code reason.now ≡ true) × (k ≤ length out.old)
          × (take k out.new ≡ take at out.old ++ specs.encode_status code reason.now)
    }
```

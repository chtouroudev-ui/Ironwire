# Guarantee card: `crates/connection`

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

### `comma_len`

The number of bytes before the first comma, or all of them.

Marks: `#[total]`

```
pub fn comma_len(buf: &[u8]) -> usize
    ensures { result ≡ specs.comma_len buf.now }
    ensures within { result ≤ length buf.now }
```

### `vis_len`

The length of `buf` without the spaces and tabs at its end.

Marks: `#[total]`

```
pub fn vis_len(buf: &[u8]) -> usize
    ensures { result ≡ specs.vis_len buf.now }
    ensures within { result ≤ length buf.now }
```

### `item_is`

Whether a list item is `pat` (lower case), ignoring case and the white space around it.

Marks: `#[total]`

```
pub fn item_is(pat: &[u8], item: &[u8]) -> bool
    ensures { result ≡ specs.item_is pat.now item.now }
```

### `list_has`

Whether the comma-separated list `value` holds `pat` (lower case).

Marks: `#[total]`

```
pub fn list_has(pat: &[u8], value: &[u8]) -> bool
    ensures { result ≡ specs.list_has pat.now value.now }
```

### `has_option`

Whether a `Connection` field among the first `count` fields of `block` lists `pat` (lower case). `block` and `count` are as `parse_block` gives them.

Marks: `#[total]`

```
pub fn has_option(block: &[u8], count: usize, pat: &[u8]) -> bool
    ensures { result ≡ specs.has_option block.now count pat.now }
```

### `persistent`

Whether the connection stays open after a request of version `version` with this header block: never with `close`; for HTTP/1.1 otherwise always; for HTTP/1.0 only with `keep-alive`.

Marks: `#[total]`

```
pub fn persistent(version: Version, block: &[u8], count: usize) -> bool
    ensures { result ≡ specs.persistent version block.now count }
```

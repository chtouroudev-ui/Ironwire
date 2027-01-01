# Guarantee card: `crates/h2message`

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

### `same_host`

Whether the two are the same, whatever the case of their letters.

Marks: `#[total]`

```
pub fn same_host(one: &[u8], two: &[u8]) -> bool
    ensures { result ≡ specs.same_host one.now two.now }
```

### `start`

Before the first field.

Marks: `#[total]`

```
pub fn start() -> Told
    ensures { result ≡ specs.start }
```

### `field`

The next field after the pseudo-header fields, or `None` if the request is malformed. `authority` is the value of `:authority`, or empty if there is none.

Marks: `#[total]`

```
pub fn field(told: Told, authority: &[u8], name: &[u8], value: &[u8]) -> Option<Told>
    ensures { result ≡ specs.field told authority.now name.now value.now }
```

### `receive`

What is left of the body after a DATA frame with `size` bytes of it, without padding, or `None` if they are too many: the request is malformed.

Marks: `#[total]`

```
pub fn receive(left: Left, size: usize) -> Option<Left>
    ensures { result ≡ specs.receive left size }
```

### `end`

Whether the body may end here, with END_STREAM. If not, the request is malformed.

Marks: `#[total]`

```
pub fn end(left: Left) -> bool
    ensures { result ≡ specs.end left }
```

# Guarantee card: `crates/h2field`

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

### `same`

Whether the two are the same bytes.

Marks: `#[total]`

```
pub fn same(one: &[u8], two: &[u8]) -> bool
    ensures { result ≡ specs.same one.now two.now }
```

### `kind`

What `name` stands for.

Marks: `#[total]`

```
pub fn kind(name: &[u8]) -> Kind
    ensures { result ≡ specs.kind name.now }
```

### `start`

Before the first field.

Marks: `#[total]`

```
pub fn start() -> Seen
    ensures { result ≡ specs.start }
```

### `field`

The next field of a request, or `None` if the request is malformed: a stream error, PROTOCOL_ERROR (0x01).

Marks: `#[total]`

```
pub fn field(seen: Seen, name: &[u8], value: &[u8]) -> Option<Seen>
    ensures { result ≡ specs.field seen name.now value.now }
```

### `finish`

Whether the request has all that it needs, after its last field. If not, it is malformed too.

Marks: `#[total]`

```
pub fn finish(seen: Seen) -> bool
    ensures { result ≡ specs.finish seen }
```

### `trailer`

Whether the field may come after the body. If not, the request is malformed.

Marks: `#[total]`

```
pub fn trailer(name: &[u8], value: &[u8]) -> bool
    ensures { result ≡ specs.trailer name.now value.now }
```

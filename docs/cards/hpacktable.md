# Guarantee card: `crates/hpacktable`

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

### `static_name`

The name of field `i`.

Marks: `#[total]`

```
pub fn static_name(i: usize) -> &'static [u8]
    requires { (1 ≤ i) × (i ≤ 61) }
    ensures { result.now ≡ specs.static_name i }
```

### `static_value`

The value of field `i`, empty if the table gives it only a name.

Marks: `#[total]`

```
pub fn static_value(i: usize) -> &'static [u8]
    requires { (1 ≤ i) × (i ≤ 61) }
    ensures { result.now ≡ specs.static_value i }
```

### `resize`

Takes the oldest fields away until the table `bytes` counts for `limit` at most, and says how many bytes are still in use.

Marks: `#[total]`

```
pub fn resize(bytes: &[u8], limit: usize) -> usize
    ensures in_bounds { (result ≤ length bytes.now) × (result ≤ limit) }
    ensures kept {
        (table : List specs.Field) → bytes.now ≡ specs.stored_all table
        → take result bytes.now ≡ specs.stored_all (specs.keep limit table)
    }
```

### `lookup`

Field `index` of the table `bytes`, where 0 is the newest one, which HPACK numbers 62.

Marks: `#[total]`

```
pub fn lookup(bytes: &[u8], index: usize) -> Entry
    ensures in_bounds {
        (s n v : ℕ) → result ≡ types.Entry.At s n v → s + n + v ≤ length bytes.now
    }
    ensures found {
        (table : List specs.Field) (s n v : ℕ) → bytes.now ≡ specs.stored_all table → result ≡ types.Entry.At s n v
        → specs.nth index table ≡ Some (take n (drop s bytes.now), take v (drop (s + n) bytes.now))
    }
    ensures missing {
        (table : List specs.Field) → bytes.now ≡ specs.stored_all table → result ≡ types.Entry.Missing
        → specs.nth index table ≡ None
    }
```

### `write`

Writes `bytes` at `at`.

Marks: `#[total]`

```
pub fn write(out: &mut [u8], at: usize, bytes: &[u8])
    requires { at + length bytes.now ≤ length out.old }
    ensures { out.new ≡ specs.over out.old at bytes.now }
```

### `add`

Adds a field to the table in the first `used` bytes of `store`, after taking away the oldest ones that no longer fit in `limit`, and says how many bytes are in use. A field that is too large for the table leaves it empty.

Marks: `#[total]`

```
pub fn add(store: &mut [u8], used: usize, limit: usize, name: &[u8], value: &[u8]) -> usize
    requires { (used ≤ length store.old) × (limit ≤ length store.old) × (limit ≤ 65535) }
    ensures in_bounds { result ≤ limit }
    ensures added {
        (table : List specs.Field) → take used store.old ≡ specs.stored_all table
        → take result store.new ≡ specs.stored_all (specs.keep limit ((name.now, value.now) ∷ table))
    }
```

# Guarantee card: `crates/hpackblock`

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

### `text`

Decodes the string at the start of `buf` into the start of `out`.

Marks: `#[total]`

```
pub fn text(buf: &[u8], out: &mut [u8]) -> Text
    ensures in_bounds {
        (n e : ℕ) → result ≡ types.Text.At n e → (n ≤ length out.old) × (e ≤ length buf.now)
    }
    ensures read {
        (n e : ℕ) → result ≡ types.Text.At n e → specs.TextAt buf.now (take n out.new) (drop e buf.now)
    }
    ensures right {
        (text rest : List ℕ) → specs.TextAt buf.now text rest
        → specs.TextRight result (length out.old) out.new buf.now text rest
    }
```

### `known`

Writes the name of field `i` of the two tables, and its value if `whole`.

Marks: `#[total]`

```
pub fn known(table: &[u8], i: usize, whole: bool, out: &mut [u8]) -> Known
    ensures in_bounds { (n v : ℕ) → result ≡ types.Known.At n v → n + v ≤ length out.old }
    ensures read {
        (fields : List specs.Field) (n v : ℕ) → table.now ≡ specs.stored_all fields → result ≡ types.Known.At n v
        → (f : specs.Field) × (specs.field_at i fields ≡ Some f) × (n ≡ length f.0)
        × (v ≡ length (cond whole f.1 [])) × (take (n + v) out.new ≡ f.0 ++ cond whole f.1 [])
    }
    ensures right {
        (fields : List specs.Field) (f : specs.Field) → table.now ≡ specs.stored_all fields
        → specs.field_at i fields ≡ Some f
        → specs.KnownRight result (length out.old) (length f.0 + length (cond whole f.1 []))
    }
```

### `indexed`

Writes field `i` of the two tables, as `hpacktable` stores a field.

Marks: `#[total]`

```
pub fn indexed(table: &[u8], i: usize, out: &mut [u8]) -> Stored
    requires { length out.old ≤ 65535 }
    ensures in_bounds { (n v e : ℕ) → result ≡ types.Stored.At n v e → 4 + n + v ≤ length out.old }
    ensures read {
        (fields : List specs.Field) (n v e : ℕ) → table.now ≡ specs.stored_all fields → result ≡ types.Stored.At n v e
        → (f : specs.Field) × (specs.field_at i fields ≡ Some f) × (e ≡ 0)
        × (take (4 + n + v) out.new ≡ specs.stored f)
    }
    ensures right {
        (fields : List specs.Field) (f : specs.Field) (bytes : List ℕ) → table.now ≡ specs.stored_all fields
        → specs.field_at i fields ≡ Some f
        → specs.StoredRight result (length out.old) out.new bytes f bytes
    }
```

### `literal`

Reads the strings of a literal field at the start of `buf`: its name, if `i` is 0 and no table gives it, and its value. Writes the field as `hpacktable` stores one.

Marks: `#[total]`

```
pub fn literal(table: &[u8], i: usize, buf: &[u8], out: &mut [u8]) -> Stored
    requires { length out.old ≤ 65535 }
    ensures in_bounds {
        (n v e : ℕ) → result ≡ types.Stored.At n v e → (4 + n + v ≤ length out.old) × (e ≤ length buf.now)
    }
    ensures read {
        (fields : List specs.Field) (n v e : ℕ) → table.now ≡ specs.stored_all fields → result ≡ types.Stored.At n v e
        → (f : specs.Field) × (n ≡ length f.0) × (v ≡ length f.1)
        × specs.LiteralAt i fields buf.now f (drop e buf.now)
        × (take (4 + n + v) out.new ≡ specs.stored f)
    }
    ensures right {
        (fields : List specs.Field) (f : specs.Field) (rest : List ℕ) → table.now ≡ specs.stored_all fields
        → specs.LiteralAt i fields buf.now f rest
        → specs.StoredRight result (length out.old) out.new buf.now f rest
    }
```

### `line`

Reads the line at the start of `buf`. The dynamic table is in the first `used` bytes of `store`, and `limit` is its limit. A new limit is only allowed in front of all fields, when `fresh`, and up to `max`.

Marks: `#[total]`

```
pub fn line(
    buf: &[u8],
    store: &mut [u8],
    used: usize,
    limit: usize,
    max: usize,
    fresh: bool,
    out: &mut [u8],
) -> Step
    requires {
        (used ≤ length store.old) × (limit ≤ length store.old) × (max ≤ length store.old)
        × (length store.old ≤ 65535) × (length out.old ≤ 65535)
    }
    ensures field_bounds {
        (n e u : ℕ) → result ≡ types.Step.Field n e u
        → (n ≤ length out.old) × (1 ≤ e) × (e ≤ length buf.now) × (u ≤ length store.old)
    }
    ensures size_bounds {
        (l e u : ℕ) → result ≡ types.Step.Size l e u
        → (l ≤ max) × (1 ≤ e) × (e ≤ length buf.now) × (u ≤ length store.old)
    }
    ensures same_length { length store.new ≡ length store.old }
    ensures field {
        (table : List specs.Field) (n e u : ℕ) → take used store.old ≡ specs.stored_all table
        → result ≡ types.Step.Field n e u
        → (f : specs.Field) × (after : List specs.Field)
        × specs.LineAt max (fresh, limit, table) buf.now (f ∷ []) (false, limit, after) (drop e buf.now)
        × (take n out.new ≡ specs.stored f) × (take u store.new ≡ specs.stored_all after)
    }
    ensures size {
        (table : List specs.Field) (l e u : ℕ) → take used store.old ≡ specs.stored_all table
        → result ≡ types.Step.Size l e u
        → (after : List specs.Field)
        × specs.LineAt max (fresh, limit, table) buf.now [] (fresh, l, after) (drop e buf.now)
        × (take u store.new ≡ specs.stored_all after)
    }
    ensures right {
        (table : List specs.Field) (fields : List specs.Field) (t : specs.State) (rest : List ℕ)
        → take used store.old ≡ specs.stored_all table
        → specs.LineAt max (fresh, limit, table) buf.now fields t rest
        → specs.StepRight result (length out.old) out.new store.new buf.now (fresh, limit, table) fields t rest
    }
```

### `decode_block`

Decodes the whole block `block` into the start of `out`, which bounds what it decodes to: each field takes its name, its value and 4 bytes, as `hpacktable` stores one, so `hpacktable::lookup` finds them again. The dynamic table is in the first `used` bytes of `store`, with the limit `limit`, and a block may set a new one up to `max`. After `TooLong` or `Invalid` the table is of no more use, and the connection has to end.

Marks: `#[total]`

```
pub fn decode_block(
    block: &[u8],
    store: &mut [u8],
    used: usize,
    limit: usize,
    max: usize,
    out: &mut [u8],
) -> Block
    requires {
        (used ≤ length store.old) × (limit ≤ length store.old) × (max ≤ length store.old)
        × (length store.old ≤ 65535) × (length out.old ≤ 65535)
    }
    ensures in_bounds {
        (n u l : ℕ) → result ≡ types.Block.Complete n u l
        → (n ≤ length out.old) × (u ≤ length store.old) × (l ≤ length store.old)
    }
    ensures read {
        (table : List specs.Field) (n u l : ℕ) → take used store.old ≡ specs.stored_all table
        → result ≡ types.Block.Complete n u l
        → (fields : List specs.Field) × (after : List specs.Field)
        × specs.IsBlock max limit table block.now fields l after
        × (take n out.new ≡ specs.stored_all fields) × (take u store.new ≡ specs.stored_all after)
    }
    ensures right {
        (table : List specs.Field) (fields : List specs.Field) (l : ℕ) (after : List specs.Field)
        → take used store.old ≡ specs.stored_all table
        → specs.IsBlock max limit table block.now fields l after
        → specs.BlockRight result (length out.old) out.new store.new fields l after
    }
```

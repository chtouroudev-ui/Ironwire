# Guarantee card: `crates/hpack`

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

### `part`

What the seven bits `c` are worth in byte `i` after the prefix.

Marks: `#[total]`

```
pub fn part(c: u8, i: usize) -> usize
    requires { c < 128 }
    ensures { result ≡ specs.part c i }
    ensures small { result ≤ 266338304 }
```

### `int_rest`

Reads the bytes after a full prefix, which is worth `start`.

Marks: `#[total]`

```
pub fn int_rest(start: usize, buf: &[u8]) -> Int
    requires { start ≤ 255 }
    ensures { result ≡ specs.int_from 0 start buf.now }
    ensures in_bounds { (n e : ℕ) → result ≡ types.Int.Complete n e → (e ≤ length buf.now + 1) × (2 ≤ e) }
```

### `parse_int`

Reads the integer at the start of `buf`. `mask` is the largest value of its prefix, `2^N - 1` for N bits; the bits above it are left out.

Marks: `#[total]`

```
pub fn parse_int(mask: usize, buf: &[u8]) -> Int
    requires { mask ≤ 255 }
    ensures { result ≡ specs.parse_int mask buf.now }
    ensures in_bounds { (n e : ℕ) → result ≡ types.Int.Complete n e → (e ≤ length buf.now) × (1 ≤ e) }
    ensures settled {
        ¬ (specs.parse_int mask buf.now ≡ types.Int.Partial)
        → (more : List ℕ) → specs.parse_int mask (buf.now ++ more) ≡ specs.parse_int mask buf.now
    }
```

### `huffman`

Whether the string at the start of `buf` is Huffman coded.

Marks: `#[total]`

```
pub fn huffman(buf: &[u8]) -> bool
    ensures { result ≡ specs.huffman buf.now }
```

### `parse_str`

Reads the string at the start of `buf`, of at most `max` octets as they are sent. The octets are not decoded.

Marks: `#[total]`

```
pub fn parse_str(max: usize, buf: &[u8]) -> Str
    ensures { result ≡ specs.parse_str max buf.now }
    ensures in_bounds {
        (h : Bool) (s n : ℕ) → result ≡ types.Str.Complete h s n → (s + n ≤ length buf.now) × (n ≤ max)
    }
    ensures settled {
        ¬ (specs.parse_str max buf.now ≡ types.Str.Partial)
        → (more : List ℕ) → specs.parse_str max (buf.now ++ more) ≡ specs.parse_str max buf.now
    }
```

### `parse_line`

Reads the start of the field line at the start of `buf`, up to its first string if it has one.

Marks: `#[total]`

```
pub fn parse_line(buf: &[u8]) -> Line
    ensures { result ≡ specs.parse_line buf.now }
    ensures indexed_bounds {
        (i e : ℕ) → result ≡ types.Line.Indexed i e → (1 ≤ i) × (1 ≤ e) × (e ≤ length buf.now)
    }
    ensures literal_bounds {
        (k : types.Kind) (i e : ℕ) → result ≡ types.Line.Literal k i e → (1 ≤ e) × (e ≤ length buf.now)
    }
    ensures resize_bounds {
        (n e : ℕ) → result ≡ types.Line.Resize n e → (1 ≤ e) × (e ≤ length buf.now)
    }
    ensures settled {
        ¬ (specs.parse_line buf.now ≡ types.Line.Partial)
        → (more : List ℕ) → specs.parse_line (buf.now ++ more) ≡ specs.parse_line buf.now
    }
```

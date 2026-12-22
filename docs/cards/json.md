# Guarantee card: `crates/json`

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
| Tests | 6 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `is_digit`

Whether `c` is an ASCII digit.

Marks: `#[total]`

```
pub fn is_digit(c: u8) -> bool
    ensures { result ≡ specs.is_digit c }
```

### `step`

The next state of the number machine (see `specs/Lib.antt`), or 9 if `c` cannot continue the number.

Marks: `#[total]`

```
pub fn step(st: usize, c: u8) -> usize
    ensures { result ≡ specs.step st c }
```

### `accepting`

Whether a number may end in state `st`.

Marks: `#[total]`

```
pub fn accepting(st: usize) -> bool
    ensures { result ≡ specs.accepting st }
```

### `number`

Reads the JSON number at the start of `buf`: `Complete(n)` if its first `n` bytes are a number that the next byte cannot continue.

Marks: `#[total]`

```
pub fn number(buf: &[u8]) -> Number
    ensures { result ≡ specs.number buf.now }
    ensures within { (n : ℕ) → result ≡ types.Number.Complete n → n ≤ length buf.now }
```

### `in_range`

Whether `lo <= c <= hi`.

Marks: `#[total]`

```
pub fn in_range(lo: u8, hi: u8, c: u8) -> bool
    ensures { result ≡ specs.in_range lo hi c }
```

### `is_hex`

Whether `c` is a hex digit.

Marks: `#[total]`

```
pub fn is_hex(c: u8) -> bool
    ensures { result ≡ specs.is_hex c }
```

### `is_escape`

Whether `\c` is one of the one-letter escapes.

Marks: `#[total]`

```
pub fn is_escape(c: u8) -> bool
    ensures { result ≡ specs.is_escape c }
```

### `first_byte`

The state after the first byte of a character (see the spec).

Marks: `#[total]`

```
pub fn first_byte(c: u8) -> usize
    ensures { result ≡ specs.first_byte c }
```

### `str_step`

The next state of the string machine (see `specs/Lib.antt`).

Marks: `#[total]`

```
pub fn str_step(st: usize, c: u8) -> usize
    ensures { result ≡ specs.str_step st c }
```

### `string`

Reads the JSON string at the start of `buf`: `Complete(n)` if its first `n` bytes are a string, both quotes included.

Marks: `#[total]`

```
pub fn string(buf: &[u8]) -> Str
    ensures { result ≡ specs.string buf.now }
    ensures within { (n : ℕ) → result ≡ types.Str.Complete n → n ≤ length buf.now }
```

### `is_ws`

Whether `c` is JSON white space.

Marks: `#[total]`

```
pub fn is_ws(c: u8) -> bool
    ensures { result ≡ specs.is_ws c }
```

### `starts`

Whether `r` starts with `p`.

Marks: `#[total]`

```
pub fn starts(p: &[u8], r: &[u8]) -> bool
    ensures { result ≡ specs.starts p.now r.now }
```

### `lit_len`

The length of `true`, `false` or `null` at the start of `r`, or 0.

Marks: `#[total]`

```
pub fn lit_len(r: &[u8]) -> usize
    ensures { result ≡ specs.lit_len r.now }
    ensures within { result ≤ length r.now }
```

### `str_len`

The length of the string at the start of `r`, or 0.

Marks: `#[total]`

```
pub fn str_len(r: &[u8]) -> usize
    ensures { result ≡ specs.str_len r.now }
    ensures within { result ≤ length r.now }
```

### `num_len`

The length of the number at the start of `r`, or 0.

Marks: `#[total]`

```
pub fn num_len(r: &[u8]) -> usize
    ensures { result ≡ specs.num_len r.now }
    ensures within { result ≤ length r.now }
```

### `scalar_len`

The length of the scalar value at the start of `r`, whose first byte is `c`, or 0.

Marks: `#[total]`

```
pub fn scalar_len(c: u8, r: &[u8]) -> usize
    ensures { result ≡ specs.scalar_len c r.now }
    ensures within { result ≤ length r.now }
```

### `adv`

How many bytes the next token takes, in state `st` at depth `d` with the stack `s`; 0 if it is not allowed there.

Marks: `#[total]`

```
pub fn adv(st: usize, d: usize, s: usize, c: u8, r: &[u8]) -> usize
    requires { 0 < length r.now }
    ensures { result ≡ specs.adv st d s c r.now }
    ensures within { result ≤ length r.now }
```

### `head`

The first byte of `r`, or 0 if there is none.

Marks: `#[total]`

```
pub fn head(r: &[u8]) -> u8
    ensures { result ≡ specs.head r.now }
```

### `nst`

The state after the token.

Marks: `#[total]`

```
pub fn nst(st: usize, s: usize, c: u8) -> usize
    ensures { result ≡ specs.nst st s c }
```

### `opens`

Marks: `#[total]`

```
pub fn opens(st: usize, c: u8) -> bool
    ensures { result ≡ specs.opens st c }
```

### `closes`

Marks: `#[total]`

```
pub fn closes(st: usize, c: u8) -> bool
    ensures { result ≡ specs.closes st c }
```

### `nd`

The depth after the token.

Marks: `#[total]`

```
pub fn nd(st: usize, d: usize, c: u8) -> usize
    ensures { result ≡ specs.nd st d c }
```

### `ns`

The stack after the token.

Marks: `#[total]`

```
pub fn ns(st: usize, s: usize, c: u8) -> usize
    ensures { result ≡ specs.ns st s c }
```

### `valid`

Whether `buf` is exactly one JSON value (RFC 8259), with white space around it, nested at most `MAX_DEPTH` deep.

Marks: `#[total]`

```
pub fn valid(buf: &[u8]) -> bool
    ensures { result ≡ specs.valid buf.now }
```

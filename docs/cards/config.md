# Guarantee card: `crates/config`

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

### `is_sp`

Marks: `#[total]`

```
pub fn is_sp(c: u8) -> bool
    ensures { result ≡ specs.is_sp c }
```

### `is_key`

Marks: `#[total]`

```
pub fn is_key(c: u8) -> bool
    ensures { result ≡ specs.is_key c }
```

### `is_val`

Marks: `#[total]`

```
pub fn is_val(c: u8) -> bool
    ensures { result ≡ specs.is_val c }
```

### `ln_step`

The next state of the line machine (see the spec).

Marks: `#[total]`

```
pub fn ln_step(st: usize, c: u8) -> usize
    ensures { result ≡ specs.ln_step st c }
```

### `parse_line`

Reads one line (without its LF).

Marks: `#[total]`

```
pub fn parse_line(line: &[u8]) -> Line
    ensures { result ≡ specs.parse_line line.now }
    ensures within { (a b c d : ℕ) → result ≡ types.Line.Pair a b c d → (a + b ≤ length line.now) × (c + d ≤ length line.now) }
```

### `line_end`

The length of the line at the start of `r`, without its LF.

Marks: `#[total]`

```
pub fn line_end(r: &[u8]) -> usize
    ensures { result ≡ specs.line_end r.now }
    ensures within { result ≤ length r.now }
```

### `starts`

Whether `r` starts with `p`.

Marks: `#[total]`

```
pub fn starts(p: &[u8], r: &[u8]) -> bool
    ensures { result ≡ specs.starts p.now r.now }
```

### `key_is`

Whether the key at `ks` in `line`, of length `kl`, is `key`.

Marks: `#[total]`

```
pub fn key_is(key: &[u8], line: &[u8], ks: usize, kl: usize) -> bool
    ensures { result ≡ specs.key_is key.now line.now ks kl }
```

### `on_line`

What one line, at `pos` in the file, says to a search for `key`.

Marks: `#[total]`

```
pub fn on_line(key: &[u8], pos: usize, line: &[u8]) -> Step
    requires { pos + length line.now ≤ 18446744073709551615 }
    ensures { result ≡ specs.on_line key.now pos line.now }
```

### `get`

Finds the first setting of `key` in the file `buf`. Call `check` first to refuse a file with a bad line after it.

Marks: `#[total]`

```
pub fn get(key: &[u8], buf: &[u8]) -> Setting
    ensures { result ≡ specs.get key.now buf.now }
```

### `line_ok`

Marks: `#[total]`

```
pub fn line_ok(line: &[u8]) -> bool
    ensures { result ≡ specs.line_ok line.now }
```

### `check`

Whether every line of the file can be read.

Marks: `#[total]`

```
pub fn check(buf: &[u8]) -> bool
    ensures { result ≡ specs.check buf.now }
```

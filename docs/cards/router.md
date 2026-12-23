# Guarantee card: `crates/router`

_Written by `scripts/cards.py` from the sources and the build's outputs; do not edit. `docs/trust.md` says what each claim rests on._

| | |
|---|---|
| Rule | `rattle_library`, proofs checked |
| Compiler | `rattle 178810e5606b0129` (the fingerprint the build records) |
| Target | `x86_64-linux` |
| Verdicts made | `tests_harness.verdict`, `tests_io_harness.verdict` (the test programs, which hold the whole crate) |
| Axioms | none: no verdict lists one (`*.verdict.axioms`) |
| Admitted or postulated | none in `src/`, `specs/` or `proofs/` |
| IO | `specs/Allows.antt`, proven by the build: `compile`: `allocations`; `tests`: `unrestricted`; every other function: `no_more` |
| Tests | 11 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `starts_with`

Whether `buf` starts with the byte `b`.

Marks: `#[total]`

```
pub fn starts_with(buf: &[u8], b: u8) -> bool
    ensures { result ≡ specs.starts_with buf.now b }
    ensures not_empty { result ≡ true → 1 ≤ length buf.now }
```

### `seg_len`

The length of the segment at the start of `buf`: the bytes before the first `/`, or all of them.

Marks: `#[total]`

```
pub fn seg_len(buf: &[u8]) -> usize
    ensures { result ≡ specs.seg_len buf.now }
    ensures in_bounds { result ≤ length buf.now }
```

### `same`

Whether `a` and `b` hold the same bytes.

Marks: `#[total]`

```
pub fn same(a: &[u8], b: &[u8]) -> bool
    ensures { result ≡ specs.same a.now b.now }
```

### `seg_eq`

Compares the segment at the start of `p` (the bytes before its first `/`, or all of them) with the one at the start of `q`, in one pass that stops at the first byte that differs.

Marks: `#[total]`

```
pub fn seg_eq(p: &[u8], q: &[u8]) -> Seg
    ensures { result ≡ specs.seg_eq p.now q.now }
    ensures in_bounds { (k : ℕ) → result ≡ types.Seg.Same k → (k ≤ length p.now) × (k ≤ length q.now) }
```

### `match_route`

Matches `path` against `pattern`, such as `/users/:id/posts`, one segment at a time. A pattern segment that starts with `:` is a parameter and matches any segment of the path that is not empty; any other segment has to be equal, byte for byte, compared in one pass by `seg_eq`. Both start with `/`.

Marks: `#[total]`

```
pub fn match_route(pattern: &[u8], path: &[u8]) -> Route
    ensures { result ≡ specs.match_route pattern.now path.now }
    ensures counted { (n : ℕ) → result ≡ types.Route.Match n → n ≤ length pattern.now }
```

### `param`

Finds parameter number `k` (from 0) of `path` under `pattern`. It does not look at the segments after that parameter, so call it once `match_route` gave `Match`.

Marks: `#[total]`

```
pub fn param(pattern: &[u8], path: &[u8], k: usize) -> Param
    ensures { result ≡ specs.param pattern.now path.now k }
    ensures in_bounds { (s v : ℕ) → result ≡ types.Param.At s v → (1 ≤ v) × (s + v ≤ length path.now) }
```

### `until_bytes`

The number of bytes before the first `stop` in `buf`, or all of them, one byte at a time.

Marks: `#[total]`

```
pub fn until_bytes(buf: &[u8], stop: u8) -> usize
    ensures { result ≡ specs.until buf.now stop }
    ensures in_bounds { result ≤ length buf.now }
```

### `until`

The number of bytes before the first `stop` in `buf`, or all of them: 16 bytes at a time while 16 are left, then one at a time.

Marks: `#[total]`

```
pub fn until(buf: &[u8], stop: u8) -> usize
    ensures { result ≡ specs.until buf.now stop }
    ensures in_bounds { result ≤ length buf.now }
```

### `next`

How many bytes the first line of `buf` takes, with its LF if it has one.

Marks: `#[total]`

```
pub fn next(buf: &[u8]) -> usize
    ensures { result ≡ specs.next buf.now }
    ensures in_bounds { result ≤ length buf.now }
    ensures moves { 1 ≤ length buf.now → 1 ≤ result }
```

### `dispatch`

Picks the route of `method` and `path` in `table`. The table is text, one route per line: the method, one space, the pattern, such as `GET /users/:id`. Lines end with LF (the last may not). The first route whose pattern matches the path and whose method is the request's wins.

Marks: `#[total]`

```
pub fn dispatch(table: &[u8], method: &[u8], path: &[u8]) -> Dispatch
    ensures { result ≡ specs.dispatch table.now method.now path.now }
    ensures in_bounds { (i s v : ℕ) → result ≡ types.Dispatch.Found i s v → s + v ≤ length table.now }
```

### `slashes`

The number of `/` in `buf`.

Marks: `#[total]`

```
pub fn slashes(buf: &[u8]) -> usize
    ensures { result ≡ specs.slashes buf.now }
    ensures in_bounds { result ≤ length buf.now }
```

### `key_len`

The key of a pattern's first segment: 1 + its length when the pattern starts with `/` and that segment is not a parameter, else 0.

Marks: `#[total]`

```
pub fn key_len(p: &[u8]) -> usize
    ensures { result ≡ specs.key_len p.now }
```

### `key_head`

The first byte of the first segment, 0 if that segment is empty.

Marks: `#[total]`

```
pub fn key_head(p: &[u8]) -> usize
    ensures { result ≡ specs.key_head p.now }
```

### `path_len`

1 + the length of a path's first segment when it starts with `/`, else 0.

Marks: `#[total]`

```
pub fn path_len(q: &[u8]) -> usize
    ensures { result ≡ specs.path_len q.now }
```

### `compile`

Builds the index of a route table, once: eight numbers per line (the bytes to the next line, the line's length, the method's length, the number of `/` in the pattern, `key_len` and `key_head` of the pattern, and how many lines from this one share that key, and their bytes). Pass it to `dispatch_indexed`. A table where many routes share a key takes a time that grows with the square of their number to compile.

```
pub fn compile(table: &[u8]) -> Vec<usize>
    ensures { result ≡ specs.compile table.now }
```

### `dispatch_indexed`

The same answer as `dispatch`, with the table's index from `compile`: it does not search for line ends, and it skips, without matching, a route whose number of `/` differs from the path's, and it jumps over all the routes in a row whose first segment is a literal of another length or first byte than the path's.

Marks: `#[total]`

```
pub fn dispatch_indexed(table: &[u8], index: &[usize], method: &[u8], path: &[u8]) -> Dispatch
    requires { index.now ≡ specs.compile table.now }
    ensures { result ≡ specs.dispatch table.now method.now path.now }
    ensures in_bounds { (i s v : ℕ) → result ≡ types.Dispatch.Found i s v → s + v ≤ length table.now }
```

### `parse_number`

Reads an unsigned decimal number, such as an id in a path: one or more digits, nothing else, at most `MAX_NUMBER`. Leading zeros are allowed.

Marks: `#[total]`

```
pub fn parse_number(buf: &[u8]) -> Digits
    ensures { result ≡ specs.parse_number buf.now }
    ensures in_bounds { (n : ℕ) → result ≡ types.Digits.Valid n → n ≤ 999999999999999999 }
```

### `is_hex`

Whether `b` is a hexadecimal digit.

Marks: `#[total]`

```
pub fn is_hex(b: u8) -> bool
    ensures { result ≡ specs.is_hex b }
```

### `hex_value`

The value of a hexadecimal digit.

Marks: `#[total]`

```
pub fn hex_value(b: u8) -> u8
    requires { specs.is_hex b ≡ true }
    ensures { result ≡ specs.hex_value b }
    ensures small { result < 16 }
```

### `piece`

Decodes the byte at the start of `buf`.

Marks: `#[total]`

```
pub fn piece(buf: &[u8]) -> Piece
    ensures { result ≡ specs.piece buf.now }
    ensures in_bounds { (d w : ℕ) → result ≡ types.Piece.Byte d w → (1 ≤ w) × (w ≤ length buf.now) }
```

### `allowed`

Whether a value may hold the decoded byte `d`: never NUL, and `/` only if `slash` is true.

Marks: `#[total]`

```
pub fn allowed(d: u8, slash: bool) -> bool
    ensures { result ≡ specs.allowed d slash }
```

### `check_value`

Checks that `buf` percent-decodes well, and gives its decoded length. A path parameter is checked with `slash` false, so that `%2F` can never add a segment; a query value may allow it.

Marks: `#[total]`

```
pub fn check_value(buf: &[u8], slash: bool) -> Decoded
    ensures { result ≡ specs.check_value buf.now slash }
    ensures in_bounds { (n : ℕ) → result ≡ types.Decoded.Valid n → n ≤ length buf.now }
```

### `skip`

The number of bytes up to the first `stop` in `buf`, with it if there is one.

Marks: `#[total]`

```
pub fn skip(buf: &[u8], stop: u8) -> usize
    ensures { result ≡ specs.skip buf.now stop }
    ensures in_bounds { result ≤ length buf.now }
    ensures moves { 1 ≤ length buf.now → 1 ≤ result }
```

### `query_value`

Finds the value of `key` in `query`, the part of the target after `?`: `key=value` pairs separated by `&`. The first pair whose key is `key`, byte for byte and still encoded, wins; a pair with no `=` has an empty value.

Marks: `#[total]`

```
pub fn query_value(query: &[u8], key: &[u8]) -> Query
    ensures { result ≡ specs.query_value query.now key.now }
    ensures in_bounds { (s v : ℕ) → result ≡ types.Query.At s v → s + v ≤ length query.now }
```

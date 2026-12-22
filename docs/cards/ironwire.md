# Guarantee card: `crates/ironwire`

_Written by `scripts/cards.py` from the sources and the build's outputs; do not edit. `docs/trust.md` says what each claim rests on._

| | |
|---|---|
| Rule | `rattle_library`, proofs checked |
| Compiler | `rattle 178810e5606b0129` (the fingerprint the build records) |
| Target | `x86_64-linux` |
| Verdicts made | `tests_harness.verdict`, `tests_io_harness.verdict` (the test programs, which hold the whole crate) |
| Axioms | none: no verdict lists one (`*.verdict.axioms`) |
| Admitted or postulated | none in `src/`, `specs/` or `proofs/` |
| IO | `specs/Allows.antt`, proven by the build: `impl-Response`: `allocations`; `Response::impl-Drop`: `allocations`; `copy`: `allocations`; `finish`: `allocations`; `write`: `allocations`; `tests`: `unrestricted`; every other function: `no_more` |
| Tests | 2 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `param`

The `k`-th parameter of the path (`:name` in the pattern), from 0.

```
pub fn param(&self, k: usize) -> Option<&'a [u8]>
```

### `param_number`

The `k`-th parameter as a number, if it is one (at most 18 digits).

```
pub fn param_number(&self, k: usize) -> Option<usize>
```

### `query`

The raw value of the first `key=` in the query, still percent-encoded.

```
pub fn query(&self, key: &[u8]) -> Option<&'a [u8]>
```

### `query_decoded_len`

How many bytes the query value of `key` decodes to, if it is present and well encoded (no bad `%` escape, no NUL).

```
pub fn query_decoded_len(&self, key: &[u8]) -> Option<usize>
```

### `new`

A response with this status, type and body.

```
pub fn new(code: u16, reason: &'static [u8], kind: &'static [u8], body: &[u8]) -> Response
```

### `text`

200, `text/plain`.

```
pub fn text(body: &[u8]) -> Response
```

### `json`

200, `application/json`. The body is sent as it is given.

```
pub fn json(body: &[u8]) -> Response
```

### `bytes`

200, `application/octet-stream`.

```
pub fn bytes(body: &[u8]) -> Response
```

### `bad_request`

400, `text/plain`, with this message.

```
pub fn bad_request(message: &[u8]) -> Response
```

### `not_found`

404, `text/plain`.

```
pub fn not_found() -> Response
```

### `method_not_allowed`

405, `text/plain`.

```
pub fn method_not_allowed() -> Response
```

### `header`

Adds a header field. Returns false, and adds nothing, if the name or the value could make the client read another field or a different value (`response::push_field`, proven).

```
pub fn header(&mut self, name: &[u8], value: &[u8]) -> bool
```

### `write`

Writes `r` to `out`: the status line, `Content-Type`, `Content-Length`, the fields added with `header`, `Connection: close` if `close`, else `Connection: keep-alive` if `keep`, then the body.

```
pub fn write(out: &mut Vec<u8>, r: &Response, close: bool, keep: bool)
```

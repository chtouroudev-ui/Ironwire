# Guarantee card: `oneconn`

_Written by `scripts/cards.py` from the sources and the build's outputs; do not edit. `docs/trust.md` says what each claim rests on._

| | |
|---|---|
| Rule | `rattle_binary`, proofs checked, `o3 = True` |
| Compiler | `rattle 178810e5606b0129` (the fingerprint the build records) |
| Target | `x86_64-linux` and 32-bit `usize` |
| Verdicts made | `oneconn.verdict` |
| Axioms | none: no verdict lists one (`*.verdict.axioms`) |
| Admitted or postulated | none in `src/`, `specs/` or `proofs/` |
| IO | `specs/Allows.antt`, proven by the build: every function: `no_more` |
| Crate marks | `#![never_panics]` |
| Tests | 0 `#[test]` functions, proven like the rest |

## Functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `write_all`

A write may take only some of the bytes.

```
fn write_all(mut bytes: &[u8]) -> Result<(), ()>
    spec { λ run. limited_to (λ _ _. call_on "write" 1) this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new }
```

### `read_in`

Reads standard input into `buffer`. `None` is an error, or a count larger than the buffer, which Linux never gives. Written on the raw call, since `std::io::read` has no limit that a caller could cite.

```
fn read_in(buffer: &mut [u8]) -> Option<usize>
    ensures at_most { (count : ℕ) → result ≡ Some count → count ≤ length buffer.old }
    spec { λ run. limited_to (λ _ _. call_named "read") this-clauses run }
    requires io { specs.Allowed io.old × (0 < length buffer.old) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new }
```

### `wait_in`

Waits until standard input has bytes, its end or an error to give, or until `millis` milliseconds pass. `Some(false)` is the time passing; `None`, a failed call.

```
fn wait_in(millis: u32) -> Option<bool>
    spec { λ run. limited_to (λ _ _. call_named "poll") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new }
```

### `now_ms`

The monotonic clock, in milliseconds. `None` if the call fails, or if its seconds do not fit in 32 bits (136 years after the machine started).

```
fn now_ms() -> Option<u64>
    ensures small { (t : ℕ) → result ≡ Some t → t < 4398046511104 }
    spec { λ run. limited_to (λ _. call_named "clock_gettime") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new }
```

### `shift`

Moves `buf[from..to]` to the start of `buf`.

```
fn shift(buf: &mut [u8], from: usize, to: usize)
    requires { (from ≤ to) × (to ≤ length buf.old) }
    ensures { length buf.new ≡ length buf.old }
    spec { λ run. limited_to (λ _ _ _ _. no_effects) this-clauses run }
```

### `closes`

Whether to close after this request, whose head is `head`: by the rule of RFC 9112, section 9.3 (`connection::persistent`), and always for HTTP/1.0, whose keep-alive answer would need one more field.

```
fn closes(head: &[u8]) -> bool
```

### `choose`

The answer to the request whose head is `head`.

```
fn choose(head: &[u8]) -> Answer
```

### `user_answer`

Writes the answer to `GET /users/:id` into `out`, a JSON body with the id, with the proven writers of `response`, and gives its length.

```
fn user_answer(out: &mut [u8], id: usize, close: bool) -> Option<usize>
    ensures { (k : ℕ) → result ≡ Some k → k ≤ length out.old }
```

### `send`

Sends the answer, with `Connection: close` if `close`.

```
fn send(answer: Answer, close: bool) -> Result<(), ()>
    spec { λ run. limited_to (λ _ _ _. call_on "write" 1) this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new }
```

### `see`

What the first `filled` bytes of `buf` hold, for the connection machine, and where the request ends if it is complete.

```
fn see(buf: &[u8], filled: usize) -> (Event, usize)
    requires { filled ≤ length buf.now }
    ensures { result.1 ≤ filled }
```

### `serve`

Answers each request, in order, as `lifecycle` says, until the connection ends.

```
fn serve() -> Result<(), ()>
    spec { λ run. limited_to (λ _. call_named "read" ∪ call_named "poll" ∪ call_named "clock_gettime" ∪ call_on "write" 1) this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new }
```

### `main`

```
fn main() -> u8
    always io { specs.Own specs.Allowed io.log }
    spec { λ run. limited_to (λ _. call_named "read" ∪ call_named "poll" ∪ call_named "clock_gettime" ∪ call_on "write" 1) this-clauses run }
```

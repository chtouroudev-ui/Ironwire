# Guarantee card: `manyconn`

_Written by `scripts/cards.py` from the sources and the build's outputs; do not edit. `docs/trust.md` says what each claim rests on._

| | |
|---|---|
| Rule | `rattle_binary`, proofs checked, `o3 = True` |
| Compiler | `rattle 178810e5606b0129` (the fingerprint the build records) |
| Target | `x86_64-linux` and 32-bit `usize` |
| Verdicts made | `manyconn.verdict` |
| Axioms | none: no verdict lists one (`*.verdict.axioms`) |
| Admitted or postulated | none in `src/`, `specs/` or `proofs/` |
| IO | `specs/Allows.antt`, proven by the build: `write_all`: `unrestricted`; `now_ms`: `unrestricted`; `send`: `unrestricted`; `drop_slot`: `unrestricted`; `advance`: `unrestricted`; `readable`: `unrestricted`; `listener`: `unrestricted`; `watch`: `unrestricted`; `take`: `unrestricted`; `sweep`: `unrestricted`; `serve`: `unrestricted`; `main`: `unrestricted`; every other function: `no_more` |
| Crate marks | `#![never_panics]` |
| Tests | 0 `#[test]` functions, proven like the rest |

## Functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `write_all`

A write may take only some of the bytes. A client that does not read stops it after the send time limit (`SO_SNDTIMEO`), and then it fails.

Marks: `#[unconfined]`

```
fn write_all(fd: u32, mut bytes: &[u8]) -> Result<(), ()>
    spec { λ run. limited_to (λ _ _ _. call_named "write") this-clauses run }
```

### `now_ms`

The monotonic clock, in milliseconds. `None` if the call fails, or if its seconds do not fit in 32 bits (136 years after the machine started).

Marks: `#[unconfined]`

```
fn now_ms() -> Option<u64>
    ensures small { (t : ℕ) → result ≡ Some t → t < 4398046511104 }
    spec { λ run. limited_to (λ _. call_named "clock_gettime") this-clauses run }
```

### `send`

Sends the answer on `fd`, with `Connection: close` if `close`.

Marks: `#[unconfined]`

```
fn send(fd: u32, answer: Answer, close: bool) -> Result<(), ()>
    spec { λ run. limited_to (λ _ _ _ _. call_named "write") this-clauses run }
```

### `drop_slot`

Closes the connection of a slot, which epoll then forgets.

Marks: `#[unconfined]`

```
fn drop_slot(slot: &mut Slot)
    spec { λ run. limited_to (λ _ _. call_named "close") this-clauses run }
```

### `advance`

Answers what `buf[..slot.filled]` holds, as `lifecycle` says, after new bytes came. `Ok(true)` keeps the connection; `Ok(false)` and `Err` end it.

Marks: `#[unconfined]`

```
fn advance(slot: &mut Slot, buf: &mut [u8], now: u64) -> Result<bool, ()>
    requires { (slot.old.filled ≤ length buf.old) × (now < 4398046511104) }
    ensures { length buf.new ≡ length buf.old }
    spec { λ run. limited_to (λ _ _ _ _. call_named "write") this-clauses run }
```

### `readable`

Reads what came on a slot's connection, then answers it.

Marks: `#[unconfined]`

```
fn readable(slot: &mut Slot, buf: &mut [u8], now: u64) -> bool
    requires { (slot.old.filled ≤ length buf.old) × (slot.old.filled < length buf.old) × (now < 4398046511104) }
    ensures { length buf.new ≡ length buf.old }
    spec { λ run. limited_to (λ _ _ _ _. call_named "read" ∪ call_named "write") this-clauses run }
```

### `listener`

A listening socket on 127.0.0.1:`PORT`, or `None`.

Marks: `#[unconfined]`

```
fn listener() -> Option<u32>
    spec { λ run. limited_to (λ _. call_named "socket" ∪ call_named "setsockopt_reuseaddr" ∪ call_named "bind" ∪ call_named "listen") this-clauses run }
```

### `watch`

Asks epoll to say when `fd` has bytes, with `token` in its events.

Marks: `#[unconfined]`

```
fn watch(epoll: u32, fd: u32, token: u64) -> bool
    spec { λ run. limited_to (λ _ _ _ _. call_named "epoll_ctl_add") this-clauses run }
```

### `take`

Takes one waiting connection into a free slot, or closes it if none is free. `false` if `accept4` failed.

Marks: `#[unconfined]`

```
fn take(listen: u32, epoll: u32, slots: &mut [Slot], now: u64) -> bool
    requires { now < 4398046511104 }
    spec { λ run. limited_to (λ _ _ _ _ _. call_named "accept4" ∪ call_named "setsockopt_sndtimeo" ∪ call_named "epoll_ctl_add" ∪ call_named "close") this-clauses run }
```

### `sweep`

Ends the connections whose time is up, with `408` if a request had begun.

Marks: `#[unconfined]`

```
fn sweep(slots: &mut [Slot], now: u64)
    spec { λ run. limited_to (λ _ _ _. call_named "write" ∪ call_named "close") this-clauses run }
```

### `token`

The token of the `k`th event in `events`: 0 for the listener, `i + 1` for slot `i`.

```
fn token(events: &[u8], k: usize) -> usize
```

### `serve`

Marks: `#[unconfined]`

```
fn serve() -> Result<(), ()>
    spec { λ run. limited_to (λ _. call_named "socket" ∪ call_named "setsockopt_reuseaddr" ∪ call_named "bind" ∪ call_named "listen" ∪ call_named "epoll_create1" ∪ call_named "epoll_ctl_add" ∪ call_named "epoll_wait" ∪ call_named "accept4" ∪ call_named "setsockopt_sndtimeo" ∪ call_named "read" ∪ call_named "write" ∪ call_named "close" ∪ call_named "clock_gettime") this-clauses run }
```

### `main`

Marks: `#[unconfined]`

```
fn main() -> u8
    spec { λ run. limited_to (λ _. call_named "socket" ∪ call_named "setsockopt_reuseaddr" ∪ call_named "bind" ∪ call_named "listen" ∪ call_named "epoll_create1" ∪ call_named "epoll_ctl_add" ∪ call_named "epoll_wait" ∪ call_named "accept4" ∪ call_named "setsockopt_sndtimeo" ∪ call_named "read" ∪ call_named "write" ∪ call_named "close" ∪ call_named "clock_gettime") this-clauses run }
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

### `see`

What the first `filled` bytes of `buf` hold, for the connection machine, and where the request ends if it is complete.

```
fn see(buf: &[u8], filled: usize) -> (Event, usize)
    requires { filled ≤ length buf.now }
    ensures { result.1 ≤ filled }
```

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
| IO | `specs/Allows.antt`, proven by the build: every function: `no_more` |
| Crate marks | `#![never_panics]` |
| Tests | 0 `#[test]` functions, proven like the rest |

## Functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `sys_read`

Reads from a descriptor that `accept4` gave.

```
fn sys_read(fd: u32, buf: &mut [u8]) -> isize
    spec { λ run. limited_to (λ _ _ _. call_named "read") this-clauses run }
    requires io { specs.Allowed io.old × (specs.accepted io.old fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `sys_write`

Writes to a descriptor that `accept4` gave.

```
fn sys_write(fd: u32, bytes: &[u8]) -> isize
    spec { λ run. limited_to (λ _ _ _. call_named "write") this-clauses run }
    requires io { specs.Allowed io.old × (specs.accepted io.old fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `sys_close`

Closes a descriptor that `accept4` gave.

```
fn sys_close(fd: u32)
    spec { λ run. limited_to (λ _ _. call_named "close") this-clauses run }
    requires io { specs.Allowed io.old × (specs.accepted io.old fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `sys_accept`

Accepts a connection; the descriptor it gives is accepted.

```
fn sys_accept(listen: u32) -> Option<u32>
    spec { λ run. limited_to (λ _ _. call_named "accept4") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new × ((fd : ℕ) → result ≡ Some fd → specs.accepted io.new fd ≡ true) }
```

### `sys_send_limit`

A client that reads nothing stops a write for 5 s at most.

```
fn sys_send_limit(fd: u32) -> bool
    spec { λ run. limited_to (λ _ _. call_named "setsockopt_sndtimeo") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `sys_socket`

```
fn sys_socket() -> isize
    spec { λ run. limited_to (λ _. call_named "socket") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `sys_reuse`

```
fn sys_reuse(fd: u32) -> bool
    spec { λ run. limited_to (λ _ _. call_named "setsockopt_reuseaddr") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `sys_bind`

Binds to 127.0.0.1:PORT.

```
fn sys_bind(fd: u32) -> bool
    spec { λ run. limited_to (λ _ _. call_named "bind") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `sys_listen`

```
fn sys_listen(fd: u32) -> bool
    spec { λ run. limited_to (λ _ _. call_named "listen") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `sys_epoll`

```
fn sys_epoll() -> isize
    spec { λ run. limited_to (λ _. call_named "epoll_create1") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `sys_wait`

```
fn sys_wait(epoll: u32, events: &mut [u8]) -> isize
    requires { length events.old ≡ 768 }
    spec { λ run. limited_to (λ _ _ _. call_named "epoll_wait") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `write_all`

A write may take only some of the bytes. A client that does not read stops it after the send time limit (`SO_SNDTIMEO`), and then it fails.

```
fn write_all(fd: u32, mut bytes: &[u8]) -> Result<(), ()>
    spec { λ run. limited_to (λ _ _ _. call_named "write") this-clauses run }
    requires io { specs.Allowed io.old × (specs.accepted io.old fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `now_ms`

The monotonic clock, in milliseconds. `None` if the call fails, or if its seconds do not fit in 32 bits (136 years after the machine started).

```
fn now_ms() -> Option<u64>
    ensures small { (t : ℕ) → result ≡ Some t → t < 4398046511104 }
    spec { λ run. limited_to (λ _. call_named "clock_gettime") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `send`

Sends the answer on `fd`, with `Connection: close` if `close`.

```
fn send(fd: u32, answer: Answer, close: bool) -> Result<(), ()>
    spec { λ run. limited_to (λ _ _ _ _. call_named "write") this-clauses run }
    requires io { specs.Allowed io.old × (specs.accepted io.old fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `drop_slot`

Closes the connection of a slot, which epoll then forgets.

```
fn drop_slot(slot: &mut Slot)
    spec { λ run. limited_to (λ _ _. call_named "close") this-clauses run }
    ensures { slot.new.used ≡ false }
    requires io { specs.Allowed io.old × (slot.old.used ≡ true → specs.accepted io.old slot.old.fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `advance`

Answers what `buf[..slot.filled]` holds, as `lifecycle` says, after new bytes came. `Ok(true)` keeps the connection; `Ok(false)` and `Err` end it.

```
fn advance(slot: &mut Slot, buf: &mut [u8], now: u64) -> Result<bool, ()>
    requires { (slot.old.filled ≤ length buf.old) × (now < 4398046511104) }
    ensures { length buf.new ≡ length buf.old }
    spec { λ run. limited_to (λ _ _ _ _. call_named "write") this-clauses run }
    ensures { (slot.new.fd ≡ slot.old.fd) × (slot.new.used ≡ slot.old.used) }
    requires io { specs.Allowed io.old × (specs.accepted io.old slot.old.fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `readable`

Reads what came on a slot's connection, then answers it.

```
fn readable(slot: &mut Slot, buf: &mut [u8], now: u64) -> bool
    requires { (slot.old.filled ≤ length buf.old) × (slot.old.filled < length buf.old) × (now < 4398046511104) }
    ensures { length buf.new ≡ length buf.old }
    spec { λ run. limited_to (λ _ _ _ _. call_named "read" ∪ call_named "write") this-clauses run }
    ensures { (slot.new.fd ≡ slot.old.fd) × (slot.new.used ≡ slot.old.used) }
    requires io { specs.Allowed io.old × (specs.accepted io.old slot.old.fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `listener`

A listening socket on 127.0.0.1:`PORT`, or `None`.

```
fn listener() -> Option<u32>
    spec { λ run. limited_to (λ _. call_named "socket" ∪ call_named "setsockopt_reuseaddr" ∪ call_named "bind" ∪ call_named "listen") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `watch`

Asks epoll to say when `fd` has bytes, with `token` in its events.

```
fn watch(epoll: u32, fd: u32, token: u64) -> bool
    spec { λ run. limited_to (λ _ _ _ _. call_named "epoll_ctl_add") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new }
```

### `take`

Takes one waiting connection into a free slot, or closes it if none is free. `false` if `accept4` failed.

```
fn take(listen: u32, epoll: u32, slots: &mut [Slot], now: u64) -> bool
    requires { now < 4398046511104 }
    spec { λ run. limited_to (λ _ _ _ _ _. call_named "accept4" ∪ call_named "setsockopt_sndtimeo" ∪ call_named "epoll_ctl_add" ∪ call_named "close") this-clauses run }
    ensures { length slots.new ≡ length slots.old }
    requires io { specs.Allowed io.old × specs.Open (λ s. s.used) (λ s. s.fd) io.old slots.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new × specs.Open (λ s. s.used) (λ s. s.fd) io.new slots.new }
```

### `expire`

Ends the connections whose time is up, with `408` if a request had begun.

```
fn expire(slot: &mut Slot, now: u64)
    spec { λ run. limited_to (λ _ _ _. call_named "write" ∪ call_named "close") this-clauses run }
    requires io { specs.Allowed io.old × (slot.old.used ≡ true → specs.accepted io.old slot.old.fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new × (slot.new.used ≡ true → specs.accepted io.new slot.new.fd ≡ true) }
```

### `sweep`

```
fn sweep(slots: &mut [Slot], now: u64)
    spec { λ run. limited_to (λ _ _ _. call_named "write" ∪ call_named "close") this-clauses run }
    ensures { length slots.new ≡ length slots.old }
    requires io { specs.Allowed io.old × specs.Open (λ s. s.used) (λ s. s.fd) io.old slots.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new × specs.Open (λ s. s.used) (λ s. s.fd) io.new slots.new }
```

### `token`

The token of the `k`th event in `events`: 0 for the listener, `i + 1` for slot `i`.

```
fn token(events: &[u8], k: usize) -> usize
```

### `serve_slot`

Reads what came on the connection of slot `i`, and answers it; closes it if it ends, or if its buffer is not where it should be.

```
fn serve_slot(slot: &mut Slot, buffers: &mut [u8], i: usize, now: u64)
    requires { now < 4398046511104 }
    ensures { length buffers.new ≡ length buffers.old }
    spec { λ run. limited_to (λ _ _ _ _ _. call_named "read" ∪ call_named "write" ∪ call_named "close") this-clauses run }
    requires io { specs.Allowed io.old × (slot.old.used ≡ true → specs.accepted io.old slot.old.fd ≡ true) }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new × (slot.new.used ≡ true → specs.accepted io.new slot.new.fd ≡ true) }
```

### `on_slot`

Slot `i` of the table, if there is one.

```
fn on_slot(slots: &mut [Slot], buffers: &mut [u8], i: usize, now: u64)
    requires { now < 4398046511104 }
    ensures { (length slots.new ≡ length slots.old) × (length buffers.new ≡ length buffers.old) }
    spec { λ run. limited_to (λ _ _ _ _ _. call_named "read" ∪ call_named "write" ∪ call_named "close") this-clauses run }
    requires io { specs.Allowed io.old × specs.Open (λ s. s.used) (λ s. s.fd) io.old slots.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new × specs.Open (λ s. s.used) (λ s. s.fd) io.new slots.new }
```

### `on_event`

What epoll's token `t` asks: 0 for the listener, `i + 1` for slot `i`.

```
fn on_event(listen: u32, epoll: u32, slots: &mut [Slot], buffers: &mut [u8], t: usize, now: u64)
    requires { now < 4398046511104 }
    ensures { (length slots.new ≡ length slots.old) × (length buffers.new ≡ length buffers.old) }
    spec { λ run. limited_to (λ _ _ _ _ _ _ _. call_named "accept4" ∪ call_named "setsockopt_sndtimeo" ∪ call_named "epoll_ctl_add" ∪ call_named "read" ∪ call_named "write" ∪ call_named "close") this-clauses run }
    requires io { specs.Allowed io.old × specs.Open (λ s. s.used) (λ s. s.fd) io.old slots.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new × specs.Keeps io.old io.new × specs.Open (λ s. s.used) (λ s. s.fd) io.new slots.new }
```

### `serve`

```
fn serve() -> Result<(), ()>
    spec { λ run. limited_to (λ _. call_named "socket" ∪ call_named "setsockopt_reuseaddr" ∪ call_named "bind" ∪ call_named "listen" ∪ call_named "epoll_create1" ∪ call_named "epoll_ctl_add" ∪ call_named "epoll_wait" ∪ call_named "accept4" ∪ call_named "setsockopt_sndtimeo" ∪ call_named "read" ∪ call_named "write" ∪ call_named "close" ∪ call_named "clock_gettime") this-clauses run }
    requires io { specs.Allowed io.old }
    always io { specs.Own specs.Allowed io.log }
    ensures io { specs.Allowed io.new }
```

### `main`

```
fn main() -> u8
    spec { λ run. limited_to (λ _. call_named "socket" ∪ call_named "setsockopt_reuseaddr" ∪ call_named "bind" ∪ call_named "listen" ∪ call_named "epoll_create1" ∪ call_named "epoll_ctl_add" ∪ call_named "epoll_wait" ∪ call_named "accept4" ∪ call_named "setsockopt_sndtimeo" ∪ call_named "read" ∪ call_named "write" ∪ call_named "close" ∪ call_named "clock_gettime") this-clauses run }
    always io { specs.Own specs.Allowed io.log }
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

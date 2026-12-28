# ffi

The proven parsers, router, connection machine and response writers that
`server/` uses, as a shared library with a C interface,
`libironwire_core.so`, so that a Rust program can call it.

**Unproven.** The functions it calls are proven as Rattle crates, but no
verdict covers the joined library: not the exported functions, not Rattle's
adapters between the two calling conventions, not libc. Rattle's guarantee
of no undefined behaviour does not hold across foreign code.

- `src/lib.rt`: the exported functions, each with what it answers. The
  caller owns every buffer, and none keeps a pointer. `ironwire_compile`
  and the three `ironwire_push_*` allocate while they run, and free it
  before they return.
- `native/`: prints what the same functions answer in native Rattle on the
  corpus, which the tests of `framework/` compare with.

`scripts/build-core.sh` builds both and copies them to
`framework/core-lib/`, which git ignores.

## Rules kept by hand

Between the proven crates and Rust no checker looks at both sides: a proof ends
at the exported function, and Rust's compiler believes what
`framework/ironwire-core/src/raw.rs` declares. So these rules are kept by hand.
An application does not have to know them: `ironwire-core` is the only crate of
`framework/` that calls the library, and its public functions are safe. They
are for whoever changes `ffi/` or `ironwire-core`, or calls the library from
another language.

"Kept by" says what keeps a rule in `ironwire-core` today. "If broken" says
what can happen, at worst.

### Memory

| Rule | Kept by | If broken |
|---|---|---|
| A pointer and its length are one live slice: aligned, initialised, not changed by anyone during the call. The length counts elements, not bytes (`RawField`, `usize`). | every call takes both from one Rust slice | undefined behaviour |
| A pointer is never null, also for a length of 0. We only tested the empty slices of Rust, which are not null. | the same | not known |
| `out` is writable, initialised, and shares no byte with another argument. | `&mut` in Rust; `append` in `write.rs` fills the room with zeros first, and `FieldAt` has a default | undefined behaviour |
| The library keeps no pointer after the call, and hands no memory over. What it allocates (`ironwire_compile`, `ironwire_push_*`), it frees before it returns. | reading `src/lib.rt`; `tests/memory.rs` finds no growth | use after free, or a leak |

### The same declarations on both sides

| Rule | Kept by | If broken |
|---|---|---|
| `RawHead`, `RawAnswer` and `RawField` (`FieldAt` in Rust) have the same fields, in the same order, with the same types, and `repr(C)`. | changing `src/lib.rt` and `raw.rs` together; the tests compare the answers with native Rattle's | wrong numbers, or a write outside `out` |
| Every function has the same arguments and result, a slice being a pointer and then a length, and a `bool` 0 or 1. | the same | undefined behaviour |
| The numbers mean the same: `status`, `error`, versions (10, 11), phases, events, actions. | the same. An unknown `status` is a panic in Rust. **The library refuses no unknown number**: a version other than 10 is HTTP/1.1, a phase above 2 is done, an event above 4 is the time limit. | a wrong decision, without an error |
| The library and the wrapper are built from the same `src/lib.rt`. | `ironwire_interface` gives the text of `src/lib.rt`, which the library holds (`include_str!`); `ironwire-core` compares it byte for byte with its own copy, once, before its first call, and every call panics if they differ. `check_library` lets a program stop with an error when it starts. A library older than this function is refused at the first call, or at the start when linked (`undefined symbol: ironwire_interface`). Tried on 2026-12-23: with a comment added to `src/lib.rt` and only the library rebuilt, every test of `ironwire-core` panicked with the error. | any of the above |
| The library in the program is the file that the build was given. | `include_bytes!`, and `tests/embedded.rs`, which looks for the whole file in the program and for what the process has loaded. Nothing checks it again when the program starts: whoever can change the program can change the library in it. | another library's answers |
| The library is built from the same `crates/` as the native answers that the tests compare with: run `scripts/build-core.sh` after any change in `ffi/` or `crates/`. | **nothing checks it** when only `crates/` changed: the interface is the same, so the check above passes. The answers still mean the same; they are only those of the other version. | the other version's answers |

### What the proofs require

A contract with a `requires` says nothing when the caller does not meet it. Two
exported functions call one that has a condition:

| Rule | Kept by | If broken |
|---|---|---|
| `ironwire_dispatch` gets the index that `ironwire_compile` gave for the same table. | `RouteTable`: it makes the index itself, and neither can change after | the proof says nothing about the answer |
| `lifecycle::served` gets a count below 1,000. | an `if` in `ironwire_lifecycle` | the same |

The other functions accept any bytes and any numbers, but the theorem is only
useful if they are the right ones:

| Rule | Kept by |
|---|---|
| `ironwire_framing` and `ironwire_persistent` get the header block and the field count of the same complete head. | `ironwire-web/src/connection.rs` |
| `Chunked` in an HTTP/1.0 request is refused by the caller. `request::parse_request` is proven to do so, but it is not exported, and `framing` does not see the version. | the same file |
| A chunk's size can be any `usize`: compare it with a limit before adding to it. | the same file |
| `ironwire_parse_fields` gets room for all fields, at most 100. It stops without an error when `out` is full. | the same file (`MOST_FIELDS`) |
| `ironwire_param` gets the pattern that `ironwire_dispatch` found for this path. | `ironwire-web`'s router |
| A parameter or a query value is still percent-encoded. `ironwire_check_value` judges it before it is decoded, with `slash` false for a part of a path. | `ironwire-web/src/params.rs` |
| Each connection has one phase and one count, which only `ironwire_lifecycle` changes, and it is told what really happened. | `Lifecycle`, whose fields are private; the events are up to `ironwire-web` |

### Using the answers

- Numbers mean nothing unless `status` says so.
- Positions are proven to be inside the buffer, but the wrapper does not rely on
  it: `parse_head` checks the end of the head again, and the parts of fields,
  routes, paths and queries are cut with ordinary Rust slices. Lengths, sizes and
  counts are handed on as numbers, which are safe Rust too. So a wrong one can be
  a panic or a wrong answer in Rust, never a read outside the buffer.
- `ironwire_compile` writes nothing if `out` is too short, and returns the
  length that it needs. The `ironwire_push_*` do the same with `status` 2.

### Threads and the process

From Rattle's documentation (`compiler/backend/abi/ffi/README.md`):

- Load the joined file (`:joined`), never the image (`:image`). It stays
  loaded (`-z nodelete`). `ironwire-core` has that file inside and gives it to
  `dlopen` from memory (`src/embedded.rs`).
- Any thread may call. No signal handler may, and nothing may unwind or
  `longjmp` past a call.
- A Rattle panic ends the process. `catch_unwind` does not see it.
- Memory has to be freed on the side that allocated it.

From what we measured (`docs/benchmarks.md`):

- A call costs about 15 ns before it does anything, so
  `ironwire_parse_fields` reads all the fields of a block at once.
- A thread that Rattle did not start gets an 8 MiB Rattle stack at its
  first call (address space, not memory), and keeps it until it ends. If
  that mapping fails, the process ends. So call from threads that live
  long, such as Tokio's workers, not from one new thread per request.

### When you change this boundary

1. Change `src/lib.rt` and `framework/ironwire-core/src/raw.rs` in the same
   commit, and the tables above if a rule changes.
2. If an exported function calls a proven one with a `requires`, write here who
   meets it.
3. Every `unsafe` block says in a `SAFETY` comment why these rules hold.
4. Add the function to `native/`, so that its answers are compared with native
   Rattle's.
5. Run `scripts/build-core.sh`, then `cargo test -p ironwire-core` in
   `framework/`.

A new exported function is a new place for a mistake that no proof sees, so add
one only if the work cannot be done by those that are there.

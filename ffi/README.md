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

## Rules for callers

From Rattle's documentation (`compiler/backend/abi/ffi/README.md`):

- Load the joined file (`:joined`), never the image (`:image`). It stays
  loaded (`-z nodelete`).
- Any thread may call. No signal handler may, and nothing may unwind or
  `longjmp` past a call.
- A Rattle panic ends the process.
- Memory has to be freed on the side that allocated it. No function here
  hands any over.

From the proofs: `ironwire_dispatch` needs the index that `ironwire_compile`
gave for the same table. `RouteTable` in `ironwire-core` sees to it.

And from what we measured:

- A call costs about 15 ns before it does anything, so
  `ironwire_parse_fields` reads all the fields of a block at once.
- A thread that Rattle did not start gets an 8 MiB Rattle stack at its
  first call (address space, not memory), and keeps it until it ends. If
  that mapping fails, the process ends. So call from threads that live
  long, such as Tokio's workers, not from one new thread per request. See
  `docs/benchmarks.md`.

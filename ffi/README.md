# ffi

The proven request head parser as a shared library with a C interface,
`libironwire_core.so`, so that a Rust program can call it.

**Unproven.** `request::parse_head` is proven as a Rattle crate, but no
verdict covers the joined library: not the exported function, not Rattle's
adapters between the two calling conventions, not libc. Rattle's guarantee
of no undefined behaviour does not hold across foreign code.

- `src/lib.rt`: the one exported function, `ironwire_parse_head`. It
  allocates nothing and keeps no pointer; the caller owns the buffer.
- `native/`: prints what the parser answers in native Rattle, which the
  tests of `framework/` compare with.

`scripts/build-core.sh` builds both and copies them to
`framework/core-lib/`, which git ignores.

## Rules for callers

From Rattle's documentation (`compiler/backend/abi/ffi/README.md`):

- Load the joined file (`:joined`), never the image (`:image`). It stays
  loaded (`-z nodelete`).
- Any thread may call. No signal handler may, and nothing may unwind or
  `longjmp` past a call.
- A Rattle panic ends the process.
- Memory has to be freed on the side that allocated it.

And from what we measured:

- A thread that Rattle did not start gets an 8 MiB Rattle stack at its
  first call (address space, not memory), and keeps it until it ends. If
  that mapping fails, the process ends. So call from threads that live
  long, such as Tokio's workers, not from one new thread per request. See
  `docs/benchmarks.md`.

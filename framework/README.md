# framework

Rust code that uses Ironwire's proven parser through the shared library of
`ffi/`. **Unproven**, all of it: see `docs/trust.md`.

- `ironwire-core`: a safe `parse_head`, its tests, and a Tokio server and
  load generator that only serve to test it (`examples/`).

## Build

    scripts/build-core.sh        # once, and after a change in ffi/ or crates/: needs bazel
    cd framework && cargo test   # needs no bazel

The build script of `ironwire-core` links the library from the directory in
`IRONWIRE_CORE_LIB_DIR`. By default that is `framework/core-lib/`
(`.cargo/config.toml`), where `build-core.sh` puts it.

A program outside this workspace has to find the library when it starts, so
it needs its own rpath (its build script gets the directory as
`DEP_IRONWIRE_CORE_LIB_DIR`) or `LD_LIBRARY_PATH`.

# bench

Unproven comparison code and measurement harnesses. Nothing here is
covered by any proof, and nothing in `crates/` may depend on it.

- `rattle/`: measurement binary for `parse_request_line`, `parse_head`, `parse_chunked` and `dispatch` (`proved = False`:
  the driver itself is not proven, only the crate it calls)
- `rust/`: the same measurement with httparse, and matchit for routing;
  `rust/src/bin/load.rs` is the load generator for `server/`,
  `rust/src/bin/fuzz.rs` its mutation fuzzer and `rust/src/bin/conform.rs`
  its RFC 9112 conformance checks
- `h2/`: our HPACK decoder next to that of the crate `h2`, and what part of a request is the work of `h2`
  (`run.sh`, for [docs/study-h2-crate.md](../docs/study-h2-crate.md))
- `crud/`: the same CRUD service over PostgreSQL in Node, Python, Go and
  Spring, compared with `framework/examples/bench-crud` by its own script
  (see [`crud/README.md`](crud/README.md))

`scripts/bench.sh` builds both and runs them on `corpus/`.

# bench

Unproven comparison code and measurement harnesses. Nothing here is
covered by any proof, and nothing in `crates/` may depend on it.

- `rattle/`: measurement binary for `parse_request_line`, `parse_head`, `parse_chunked` and `dispatch` (`proved = False`:
  the driver itself is not proven, only the crate it calls)
- `rust/`: the same measurement with httparse, and matchit for routing;
  `rust/src/bin/load.rs` is the load generator for `server/`

`scripts/bench.sh` builds both and runs them on `corpus/`.

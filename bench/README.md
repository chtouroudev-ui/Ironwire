# bench

Unproven comparison code and measurement harnesses. Nothing here is
covered by any proof, and nothing in `crates/` may depend on it.

- `rattle/`: measurement binary for `parse_request_line` and `parse_head` (`proved = False`:
  the driver itself is not proven, only the crate it calls)
- `rust/`: the same measurement with httparse

`scripts/bench.sh` builds both and runs them on `corpus/`.

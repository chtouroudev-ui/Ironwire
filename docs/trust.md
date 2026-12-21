# Trust boundary

This document states exactly what Ironwire guarantees, what is only tested,
and what is assumed. It is updated with every module. If this file and the
README disagree, treat the weaker claim as true and open an issue.

## Current state

`request_line` parses a whole request line. `bazel build
//crates/request_line` checks its proofs with no admitted proof and no
added axiom.

## Per-module status

| Module | Proven | Only tested | Assumed |
|---|---|---|---|
| `request_line` | every public function, `parse_request_line` included, is total (always terminates, never panics) and returns exactly the matching function of `specs`; a `Complete(m, t, v)` line is proven to fit in the buffer (`m + t + 12 ≤ length buf`); an answer other than `Partial` is proven to stay the same whatever bytes are appended (`specs/Stable.antt`) | 72 example inputs in `src/tests.rt` (including lines of 8191, 8192 and 8193 bytes), and the 205 files of `corpus/` with every strict prefix of the valid ones, in `src/corpus.rt` | the spec matches RFC 9112 sections 2.2, 2.3 and 3, and RFC 9110 section 5.6.2 (see `docs/spec-request-line.md`) |
| `headers` | every public function is total and returns exactly the matching function of `specs`; a `Complete(m, s, v, e)` field line is proven to fit in the buffer (`m < s`, `s + v + 2 ≤ e ≤ length buf`); a `Complete(n, e)` block has `n ≤ 100` and `e ≤ length buf`; an answer of `parse_block` other than `Partial` is proven to stay the same whatever bytes are appended (`specs/Stable.antt`); the SIMD fast path of `parse_value` (`vchar_run`, 16 bytes at a time) is proven to give the same answer as the byte loop (`proofs/Fast.antt`) | 58 example inputs, and 21 more on the fast path (runs of 15, 16, 17 and 40 bytes, each stopping byte in either half of a group) in `src/tests.rt`, including 100 and 101 fields and blocks of 16 KiB and 16 KiB + 1 | the spec matches RFC 9112 section 5 and RFC 9110 sections 5.5 and 5.6 (see `docs/spec-headers.md`) |
| `request` | `parse_head` and `parse_request` are total and return exactly `specs.parse_head` (the request line's spec, then the block's spec) and `specs.parse_request` (the head, then the body as `framing` says); a `Complete(m, t, v, n, e)` head has `m + t + 12 ≤ e ≤ length buf`; an answer other than `Partial` is proven to stay the same whatever bytes are appended | 35 example inputs in `src/tests.rt`, and the 120 heads of `corpus/heads/` with every strict prefix of the valid ones, in `src/corpus.rt` | the specs of `request_line` and `headers` |
| `body` | `parse_length`, `framing`, `chunk_size` and `parse_chunked` are total and return exactly the matching function of `specs`, with positions in bounds; a `Valid(n)` length has `n ≤ 10^18 - 1`; `framing` answers `Sized` only with exactly one `Content-Length` field and no `Transfer-Encoding` field, and `Chunked` only in the opposite case (`proofs/NoSmuggling.antt`) | 98 example inputs in `src/tests.rt`, including the classic CL.TE and TE.CL smuggling headers | the spec matches RFC 9110 sections 5.1 and 8.6 and RFC 9112 sections 6 and 7.1 (see `docs/spec-body.md`) |
| `router` | `match_route`, `param` and `dispatch` are total and return exactly `specs.match_route`, `specs.param` and `specs.dispatch`; a parameter is never empty and lies inside the path, and a found pattern lies inside the table; `parse_number`, `piece`, `check_value` and `query_value` are total and equal to their spec, with no overflow and every position in bounds ; `until` searches 16 bytes at a time and is proven to give exactly `specs.until` (`proofs/Fast.antt`) ; `compile` returns exactly `specs.compile`, and `dispatch_indexed` given that index returns exactly `specs.dispatch` (`proofs/Index.antt`: a pattern only matches a path with as many `/`) | 92 example inputs in `src/tests.rt` | the spec says what a route matches; see `docs/spec-router.md` |
| `server/` | nothing: it is the unproven I/O layer (`server/README.md` lists which steps call proven code) | `scripts/load.sh`: 51 million requests with checked answers, abusive clients, `/health` after each run | Rattle's `std::net` and threads, and Linux, behave as documented; the handlers and response bytes are only tested |

For `request_line`, roadmap contract 4 is proven only without the length
limit (`proofs/Partial.antt`): a `Partial` buffer is the start of a line
that `parse_unlimited` reads as complete, but near 8 KiB that line may be
too long, so the parser may answer `Partial` for a buffer that can only end
as `TooLong`.

## What a Rattle proof gives (when it exists)

According to Rattle's documentation, a verified Rattle program without
foreign code (FFI) has no undefined behaviour, and the proven backend carries
the proof down to the x86-64 binary. Contracts (`requires` / `ensures`) are
checked against specifications written in AnTT.

## What is assumed, always

These hold for every module and are outside what any Ironwire proof covers:

- **The Rattle front end** (source to MIR) is trusted, not proven.
- **Rattle itself** is a research preview: not maintained, not security
  audited, with known holes.
- **The x86-64 Linux model** used by Rattle is assumed to match the real
  machine and kernel.
- **The specification is right.** A proof shows the code matches the spec;
  it does not show the spec matches the RFC or your intent.

## What is not covered, always

- Stack or heap exhaustion is not ruled out.
- Timing: there is no constant-time guarantee.
- Performance is measured, never proven.
- Anything in `bench/`, and any future network layer, is unproven code.

## Rules for this file

- A property moves to "Proven" only when `bazel build` checks it with no
  admitted proof and no added axiom.
- Every "Assumed" entry names what would have to fail for the guarantee to
  break.

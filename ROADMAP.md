# Roadmap

Seven phases. Each one ends with a gate: the next phase starts only when the
gate's criterion is met. There are no fixed dates, because the time proofs
take is the big unknown. Dates may be added after milestone 1, once we know
how long a proof really takes.

Networking only arrives in phase 5, because Rattle does not yet have a full
networking library. Everything before that works on in-memory buffers.

| Phase | Name | Content | Gate |
|---|---|---|---|
| 0 | Tooling | Build the Rattle toolchain; prove a small sample crate from an external Bazel module. Create this repository (README, license, NOTICE, empty crate). | `bazel build` passes outside the Rattle repository |
| 1 | HTTP request line (milestone 1) | RFC 9112 spec, contracts (total, agrees with spec), at least 200 test cases, benchmark against httparse. | All proofs pass, numbers published, tag `v0.1.0` |
| 2 | HTTP headers | Header names and values, proven size and count limits, incremental parsing (resume where the buffer ended). | A full GET request (line + headers) is proven |
| 3 | Request body and buffers | `Content-Length` and chunked encoding, rejection of ambiguous requests (request smuggling), bounded buffer pool (moved to phase 5). | No ambiguous request is accepted, proven (met, `v0.3.0`) |
| 4 | Router and validation | Route table with parameters, proven data validation, a small JSON module if the need is confirmed. | Rattle's network system calls studied and judged sufficient (met: `docs/rattle-networking.md`) |
| 5 | Experimental HTTP server | Accept, read, write loop on a socket, with the unproven part isolated and documented. Public demo. Go or Java added to comparisons only if useful. | Server stable under local load (met, `v0.5.0`) |
| 6 | Optimisation and concurrency | Multiple threads, SIMD in the parsers, latency measurements. Public write-up of the three research questions. | n/a |

## Milestone 1: HTTP request-line parser (done, `v0.1.0`)

Done on 2026-12-21. Every step below is done; contract 4 holds without the
length limit only, as `docs/spec-request-line.md` explains. The plan as
written before the work started:

Milestone 1 delivers a Rattle function that reads the first line of an
HTTP/1.1 request from an in-memory buffer, with three proven properties: no
out-of-bounds access, no panic, and a result identical to the specification.

**Scope.** The input is a byte slice (`&[u8]`), for example
`GET /users?id=42 HTTP/1.1\r\n`. The output is one of three cases:

- `Complete`: method, path, query string and version, given as positions in
  the buffer (no copy), plus the number of bytes consumed;
- `Partial`: the line is not finished yet, more bytes are needed;
- `Invalid`: the line is malformed, with a reason (invalid method, invalid
  target, unknown version, line too long, ...).

Headers, body and networking are out of scope. Headers are milestone 2.

**Specification.** `specs/Lib.antt` describes in AnTT what a valid line is
according to [RFC 9112, section 3](https://www.rfc-editor.org/rfc/rfc9112#section-3):
method = one or more `tchar`, a space, a target with no space or control
character, a space, `HTTP/1.0` or `HTTP/1.1`, then `\r\n`. It is written as a
simple, slow reference parser. The length limit (8 KiB by default) is part of
the spec.

**Contracts to prove** on `parse_request_line`:

1. `#[total]`: always terminates and never panics, whatever the input.
2. If the result is `Complete`, every returned position is inside the buffer,
   and the reference parser gives the same result.
3. If the result is `Invalid`, no extension of the buffer can become valid
   (no early rejection).
4. If the result is `Partial`, the buffer is a possible prefix of a valid
   line and does not contain `\r\n` yet.

**Steps**, each deliverable and checkable on its own:

1. Build Rattle and prove a sample crate outside the Rattle repository.
   Criterion: `bazel build` passes.
2. Add `MODULE.bazel` (pinned Rattle commit) and an empty crate that compiles.
3. Write the spec and review it against the RFC with about twenty examples;
   document every choice in `docs/spec-request-line.md`.
4. Prove the method alone first (the smallest piece), then the target, then
   the version, then the assembly.
5. Tests: at least 200 cases in `corpus/` (valid, invalid, cut at every byte,
   null bytes, lines of 8 KiB and 8 KiB + 1).
6. Benchmark against httparse on the same corpus and machine: throughput in
   MB/s, median and 99th percentile, driven by `scripts/bench.sh`.
7. Publish: "What is proven" table filled in, `docs/trust.md` up to date,
   tag `v0.1.0`.

**Success criteria.** `bazel build //crates/request_line` checks every proof
with no admitted proof and no added axiom; all tests pass; measurements are
published as they are, even if Rattle is slower. An honest "20% slower but
proven" is a success for this project.

## Milestone 2: HTTP headers (done, `v0.2.0`)

Done on 2026-12-21: the gate of phase 2 is met.

**Scope.** A new crate, `crates/headers`, reads the header section of an
HTTP/1.1 request from an in-memory buffer (RFC 9112, section 5). The body is
milestone 3.

**Steps**, each deliverable and checkable on its own:

1. One field line: name, `:`, value without the spaces around it, CRLF.
   Proven total and equal to the spec. (Done.)
2. The header block: field lines until the empty line, with a proven limit on
   the number of fields and on the total size. (Done.) A decided answer never
   changes when more bytes arrive, as in milestone 1. (Done.)
3. A full request head: the request line from `request_line`, then the header
   block. This is the gate of phase 2. (Done.)
4. Tests and corpus for headers, benchmark against httparse on whole request
   heads (a fair comparison, unlike milestone 1). (Done: about 4% slower than
   httparse, see `docs/benchmarks.md`.)

## Milestone 3: request body and ambiguous requests (done, `v0.3.0`)

Done on 2026-12-21: the gate of phase 3 is met. The buffer pool (step 5)
moves to phase 5, where the server's design will say whether it is needed.

**Scope.** A new crate, `crates/body`, decides how a request body is framed
and decodes it, from in-memory buffers (RFC 9112, section 6). The gate:
no ambiguous request is accepted, proven.

**Steps**, each deliverable and checkable on its own:

1. `Content-Length` values: digits only, bounded, no overflow. (Done.)
2. Framing from the header block: exactly one `Content-Length`, or exactly
   one `Transfer-Encoding: chunked`, or neither (no body). Every other
   combination is rejected, proven. Names compared without case. (Done,
   with a theorem stating it with field counts.)
3. A chunked body decoder, incremental like the head parsers, with proven
   limits on chunk sizes and on the total. (Done: sizes below 2^64, no
   extensions; the total is left to the server's own limit.)
4. A whole request, head then body, with `Transfer-Encoding` refused in
   HTTP/1.0. (Done: `request::parse_request`.)
5. A bounded buffer pool, if the server design of phase 5 confirms the need.
   (Moved to phase 5.)
6. Tests, corpus and benchmark against httparse's chunked decoder. (Done:
   about 6% slower, see `docs/benchmarks.md`.)


## Milestone 4: router and validation (done, `v0.4.0`)

Done on 2026-12-21.

**Gate.** Met on 2026-12-21: Rattle's sockets, threads and raw `epoll`
calls are enough for phase 5. See `docs/rattle-networking.md`.

**Scope.** A new crate, `crates/router`, picks the handler of a request from
its method and path, and checks the values a handler reads from the path
and the query, all on in-memory buffers.

**Steps**, each deliverable and checkable on its own:

1. One route: a pattern such as `/users/:id/posts` against a path, segment
   by segment, where `:name` matches one non-empty segment. Proven total,
   equal to the spec, with every parameter inside the path. (Done.)
2. A route table: the first route whose method and pattern match wins, and
   a path that no route matches gets `NotFound` (or `MethodNotAllowed` when
   only the method differs). Proven equal to the spec. (Done: the table is
   text, one `METHOD /pattern` per line.)
3. Validation of parameters: unsigned decimal numbers without overflow,
   percent-decoding that rejects bad escapes, `/` and NUL bytes once
   decoded. Proven. (Done; `/` is refused in path parameters only.)
4. The query string: `key=value` pairs split on `&`, and a look-up by key.
   (Done.)
5. Tests, corpus and a benchmark against a simple Rust router on the same
   routes. (Done: about 15 times slower than matchit, which uses a radix
   tree; a proven tree is work for phase 6.)

A JSON module is left out until a handler needs one.

## Milestone 5: experimental server (done, `v0.5.0`)

Done on 2026-12-21: the gate of phase 5 is met.

1. A server in `server/`, outside `crates/` and marked unproven: one thread
   per connection, keep-alive, pipelining, time limits, 400 / 404 / 405 /
   413, on top of `parse_request`, `dispatch` and the parameter checks.
   (Done; `server/README.md` lists what is and is not proven.)
2. A load test, `scripts/load.sh`: checked answers under keep-alive load,
   abusive clients, `/health` after each run. (Done: 51 million requests
   with 0 wrong answers, see `docs/benchmarks.md`.)
3. A demo: the routes in `server/README.md`, run locally. Putting it on a
   public address is left to the owner of the repository.
4. The buffer pool moved from phase 3: not needed. Each connection uses one
   fixed 64 KiB buffer on its thread's stack, and no allocation holds a
   request.

Not done, for phase 6: an event loop on `epoll` instead of a thread per
connection, a cap on connections, reading the `Connection` field, and a
comparison with another server.

## Phase 6: optimisation and concurrency (in progress)

**Steps**, each deliverable and checkable on its own:

1. An event loop for the server on `epoll`, with a cap on connections.
   (Done: `server ADDRESS epoll WORKERS`; close to the thread mode in
   throughput, 4 threads instead of 512, worst latency ten times lower.)
2. Faster proven parsers: find out what Rattle offers for SIMD or word-at-a-
   time scanning, and use it where the proofs can follow (header values
   first, where httparse gains most). (Done for header values: `Simd<u8,
   16>` with proven lane contracts; whole heads went from 166 ns to 74 ns,
   about twice as fast as httparse.)
3. A proven route tree, or a table compiled once, so that routing does not
   read every line. (Done: line ends found 16 bytes at a time, then an
   index built once by `compile`, with which `dispatch_indexed` skips the
   routes whose number of `/` differs from the path's; proven to give
   exactly `dispatch`'s answer. 349 ns, then 271 ns, then 65 ns per
   request; matchit 24 ns.)
4. The public write-up of the three research questions. (Done:
   `docs/findings.md`.)

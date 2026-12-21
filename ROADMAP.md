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
| 6 | Optimisation and concurrency | Multiple threads, SIMD in the parsers, latency measurements. Public write-up of the three research questions. | Done: `epoll` mode, SIMD in headers and router, route index, `docs/findings.md` |
| 7 | Responses and the handler API | Proven response encoding, the `Connection` field, an API to write handlers, the server on the route index. | Done: `crates/response`, `crates/connection`, `crates/ironwire`; the demo app is `server/src/app.rt` |
| 8 | JSON | Proven JSON parser and writer, with limits. | Parser proven total and equal to its spec; round trip proven |
| 9 | A sturdy server | Proven connection state machine, limits, config, logs, graceful shutdown. | Load and abuse tests pass with the limits from a config file |
| 10 | Database | PostgreSQL client in Rattle (wire protocol 3), connection pool. | Queries from a handler against a local PostgreSQL, under load |
| 11 | Authentication | Password hashing, sessions and signed tokens, cookies, rate limits. | Sign-up, sign-in and protected routes in the sample app |
| 12 | Deployment and the rest | HTTPS through a reverse proxy, CORS, static files, migrations, packaging. | The sample app runs behind HTTPS from one documented setup |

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

## Toward a backend framework (phases 7 to 12)

The goal from phase 7 on is a backend framework that people can use for
real work: routes, JSON, a database and sign-in, mostly proven, and fast.
It is a bet that Rattle becomes stable. Rattle is a research preview today,
not supported for production use, and has no TLS, cryptography or database
libraries; so this plan says for each phase what can be proven, what stays
unproven, and what has to be trusted. `docs/trust.md` will keep that line
up to date as each phase lands.

### Phase 7: responses and the handler API

- **Response encoding, proven:** header fields, the status line and
  `Content-Length` are done (`crates/response`): what is written is
  proven to read back, with our own header and length parsers, as exactly
  the field or number given, so no CR or LF can be injected. Still to do:
  chunked encoding on the way out, and a whole response head.
- **The `Connection` field**, proven: done (`crates/connection`): `close`
  and `keep-alive` read from the header block, and the rule of RFC 9112
  section 9.3 for HTTP/1.0 and 1.1.
- **Handler API** (unproven glue, kept small): done (`crates/ironwire`):
  a handler gets a `Request` (route, method, path parameters, query,
  body) and returns a `Response` (status, type, fields, body). Routes are
  declared once, compiled once with `compile`, and dispatched with
  `dispatch_indexed`. The demo application, `server/src/app.rt`, uses
  nothing else: this meets the gate of phase 7.
- **The server on the index:** done: both modes use `dispatch_indexed`,
  `connection::persistent` and the writers of `crates/response`; 0 wrong
  answers under load (`docs/benchmarks/2026-12-21-load-phase7/`).

### Phase 8: JSON

- **Numbers and strings:** done (`crates/json`, `number`, `string`): the
  grammar of RFC 8259, sections 6 and 7, and strict UTF-8 (RFC 3629: no
  overlong form, no surrogate), as machines over bytes, proven total and
  equal to their spec.
- **Validation:** done (`valid`): one whole document, nesting at most 32
  deep, proven total and equal to its spec.
- **Parser, proven** total and equal to a spec of RFC 8259, with limits on
  depth, size and number length; strings checked for valid UTF-8 and
  escapes. Values read without copying where possible (offsets into the
  buffer, as the HTTP parsers do).
- **Writer, proven:** escaping of strings, and a round trip theorem
  (writing a value and parsing it back gives the same value).
- Numbers: integers exactly; floating point kept as text unless asked for.

### Phase 9: a sturdy server

- **Connection state machine:** done (`crates/lifecycle`), proven, and
  used by both server modes; see below for what it states.
- **Connection state machine, proven:** what a connection may do next
  (read, answer, close), with the rule "an answer is written only for a
  complete request, in order" and the limits (size, count, time).
- **Configuration file:** done (`crates/config`, `server --config`):
  address, mode, workers, access log, idle time limit.
- **Configuration:** a simple file format with a proven parser (address,
  workers, limits, timeouts, routes' files), checked at start.
- **Access log:** done (`crates/accesslog`, `access_log = on`): escaped
  fields, proven free of LF, CR and quotes; request IDs; refused requests
  (400, 413) logged too.
- **Logs:** an access log line per request and error logs, with values
  escaped (no log injection); request IDs.
- **Graceful stop:** done (SIGTERM, SIGINT; `GET /ready` answers 503
  while stopping), in both modes.
- **Graceful shutdown** on a signal: stop accepting, finish what is in
  flight, then exit. Health and readiness routes.
- **Unproven, documented:** the socket calls themselves and the timers.

### Phase 10: database

- **PostgreSQL client in Rattle**, protocol version 3 over TCP (or a Unix
  socket). Proven: the encoding and decoding of protocol messages (lengths,
  types, row data) and the client's state machine (no query sent while
  another is in flight on the same connection).
- **Parameters only:** queries take their values as bind parameters
  (extended query protocol), never by pasting text, so SQL injection is
  ruled out by the API.
- **Pool:** a fixed number of connections shared by the workers, with time
  limits.
- **Sign-in to the database:** SCRAM-SHA-256, which needs SHA-256, HMAC and
  PBKDF2 (see phase 11). Without TLS in Rattle, the database must be on the
  same machine or a private network, or reached through a TLS tunnel;
  `docs/trust.md` will say so.

### Phase 11: authentication

- **Cryptography written in Rattle:** SHA-256, HMAC-SHA-256 and PBKDF2 (or
  scrypt). The proofs can cover memory safety, totality and constant-time
  comparison; that the code computes SHA-256 is checked against the
  official test vectors, and the spec is the algorithm itself. This is the
  most delicate part: it should be reviewed by someone who knows
  cryptography before anyone relies on it.
- **Random numbers** from the kernel (`getrandom`, which Rattle's
  `std::os::linux` has) for session IDs, salts and tokens.
- **Passwords** stored as salted, slow hashes only; comparisons in constant
  time.
- **Sessions** in the database, sent as cookies (`HttpOnly`, `Secure`,
  `SameSite`), with a proven cookie parser; **signed tokens** (HMAC) for
  APIs; CSRF protection for forms; rate limits on sign-in.

### Phase 12: deployment and the rest

- **HTTPS and a container image:** done (`deploy/`): the server in an
  image `FROM scratch` (449 kB, run as `nobody`, read-only), behind Caddy
  for TLS, health-checked on `/ready`; published on 127.0.0.1 unless you
  choose otherwise.
- **HTTPS:** Rattle has no TLS, so the documented setup puts a reverse
  proxy (Caddy or nginx) in front, which terminates TLS and forwards to
  the server on loopback. Writing TLS in Rattle is out of scope.
- **Static files:** done (`crates/paths`, `static_dir`): paths proven to
  hold no `.` or `..` segment, no hidden file, plain bytes only.
- **CORS:** done (`cors_origin`): one allowed origin or `*`, preflight
  answered.
- **CORS**, **static files** (with proven path checks: no `..` escapes),
  **request validation** helpers, **database migrations**, a container
  image and a sample app that uses every part.
- **Observability:** metrics (requests, latency, errors) on an internal
  route. Done (`metrics = on`, `GET /metrics`, Prometheus text format):
  answers by status class, refused requests, connections; latency to come.

### What we will not claim

Even with every phase done, the framework is proven where `docs/trust.md`
says, not everywhere: the compiler, the kernel, the reverse proxy, the
database and the unproven glue are trusted. Production use needs Rattle to
be stable and supported, and the security-sensitive parts (phase 11 in
particular) to be audited.

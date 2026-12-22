# Trust boundary

This document states exactly what Ironwire guarantees, what is only tested,
and what is assumed. It is updated with every module. If this file and the
README disagree, treat the weaker claim as true and open an issue.

## Current state

Every crate in the table below builds with its proofs checked:
`bazel build //crates/...` checks them all, with no admitted proof and no
added axiom (none of `specs/`, `proofs/` or `src/` uses `admit` or
`postulate`). `bazel build //oneconn` checks the one-connection server the
same way. `server/`, `ffi/` and `framework/` hold no proof.

The [guarantee cards](cards/README.md) give, for each module, what the
build itself records: each contract as the source states it, the
`Allows.antt` table, the verdicts made, the axioms they list and the
compiler's fingerprint. `scripts/cards.py` writes them, and fails with
`--check` when one no longer matches the code or the build. This table says
in words what those contracts mean and what they rest on.

## Per-module status

| Module | Proven | Only tested | Assumed |
|---|---|---|---|
| `request_line` | every public function, `parse_request_line` included, is total (always terminates, never panics) and returns exactly the matching function of `specs`; a `Complete(m, t, v)` line is proven to fit in the buffer (`m + t + 12 ≤ length buf`); an answer other than `Partial` is proven to stay the same whatever bytes are appended (`specs/Stable.antt`) | 72 example inputs in `src/tests.rt` (including lines of 8191, 8192 and 8193 bytes), and the 205 files of `corpus/` with every strict prefix of the valid ones, in `src/corpus.rt` | the spec matches RFC 9112 sections 2.2, 2.3 and 3, and RFC 9110 section 5.6.2 (see `docs/spec-request-line.md`) |
| `headers` | every public function is total and returns exactly the matching function of `specs`; a `Complete(m, s, v, e)` field line is proven to fit in the buffer (`m < s`, `s + v + 2 ≤ e ≤ length buf`); a `Complete(n, e)` block has `n ≤ 100` and `e ≤ length buf`; an answer of `parse_block` other than `Partial` is proven to stay the same whatever bytes are appended (`specs/Stable.antt`); the SIMD fast path of `parse_value` (`vchar_run`, 16 bytes at a time) is proven to give the same answer as the byte loop (`proofs/Fast.antt`) | 58 example inputs, and 21 more on the fast path (runs of 15, 16, 17 and 40 bytes, each stopping byte in either half of a group) in `src/tests.rt`, including 100 and 101 fields and blocks of 16 KiB and 16 KiB + 1 | the spec matches RFC 9112 section 5 and RFC 9110 sections 5.5 and 5.6 (see `docs/spec-headers.md`) |
| `request` | `parse_head` and `parse_request` are total and return exactly `specs.parse_head` (the request line's spec, then the block's spec) and `specs.parse_request` (the head, then the body as `framing` says); a `Complete(m, t, v, n, e)` head has `m + t + 12 ≤ e ≤ length buf`; an answer other than `Partial` is proven to stay the same whatever bytes are appended | 35 example inputs in `src/tests.rt`, and the 120 heads of `corpus/heads/` with every strict prefix of the valid ones, in `src/corpus.rt` | the specs of `request_line` and `headers` |
| `body` | `parse_length`, `framing`, `chunk_size` and `parse_chunked` are total and return exactly the matching function of `specs`, with positions in bounds; a `Valid(n)` length has `n ≤ 10^18 - 1`; `framing` answers `Sized` only with exactly one `Content-Length` field and no `Transfer-Encoding` field, and `Chunked` only in the opposite case (`proofs/NoSmuggling.antt`); `chunk_size` skips an extension only as the spec's `ext_byte`s up to CRLF, at most `max_size_line` bytes, so a bare CR or LF in an extension is `Invalid` | 98 example inputs in `src/tests.rt`, including the classic CL.TE and TE.CL smuggling headers | the spec matches RFC 9110 sections 5.1 and 8.6 and RFC 9112 sections 6 and 7.1 (see `docs/spec-body.md`) |
| `router` | `match_route`, `param` and `dispatch` are total and return exactly `specs.match_route`, `specs.param` and `specs.dispatch`; a parameter is never empty and lies inside the path, and a found pattern lies inside the table; `parse_number`, `piece`, `check_value` and `query_value` are total and equal to their spec, with no overflow and every position in bounds ; `until` searches 16 bytes at a time and is proven to give exactly `specs.until` (`proofs/Fast.antt`) ; `compile` returns exactly `specs.compile`, and `dispatch_indexed` given that index returns exactly `specs.dispatch` (`proofs/Index.antt`: a pattern only matches a path with as many `/`) | 92 example inputs in `src/tests.rt` | the spec says what a route matches; see `docs/spec-router.md` |
| `response` | `put_all`, `put_decimal`, `put_status`, `put_field` and `put_content_length` write into a fixed buffer, at `at`, exactly the bytes their `push_` twins append, or give `None` when they do not fit (`take k out.new ≡ take at out.old ++ ...`), total, and do no IO (`specs/Allows.antt`); `push_status` appends exactly `specs.encode_status code reason` when the code is from 100 to 599 and the reason holds only field-value bytes, and nothing otherwise; `push_decimal` appends exactly `specs.decimal n` for any `usize`, and `push_content_length` exactly `specs.encode_length n`; the number round trip (`proofs/Decimal.antt`): for every `n ≤ 10^18 - 1`, `body` `specs.parse_length (decimal n)` is `Valid n`; `field_ok` is total and equal to `specs.field_ok`; `push_field` appends exactly `specs.encode_field name value` when `field_ok` holds and nothing otherwise; the round trip (`proofs/Roundtrip.antt`): for any accepted name and value and any bytes after them, `headers` `specs.parse_field` reads the written line as `Complete(length name, length name + 2, length value, length name + length value + 4)`, so the bytes it reads as the value are exactly the value given | 31 example inputs in `src/tests.rt`, including a CRLF injection attempt in a field and in a reason phrase, and `Content-Length` values read back with `headers::parse_field` and `body::parse_length` | the header spec of `headers` and the length spec of `body` |
| `connection` | `comma_len`, `vis_len`, `item_is`, `list_has`, `has_option` and `persistent` are total and equal to their spec: a `Connection` field's comma-separated list is read with white space and case ignored, and `persistent` is the rule of RFC 9112 section 9.3 (never with `close`, HTTP/1.1 otherwise, HTTP/1.0 only with `keep-alive`) | 20 example inputs in `src/tests.rt` | the spec matches RFC 9110 section 7.6.1 and RFC 9112 section 9.3 |
| `json` | `valid`, `number` and `string`, and every function they call, are total and equal to their spec; `valid` reads one value with white space around it, objects and arrays nested at most 32 deep, every closing bracket matching its opener; a `Complete(n)` number or string has `n ≤ length buf` | 93 example inputs (42 whole documents: trailing commas, missing colons, unquoted keys, mismatched brackets, `truex`, depth 32 and 33, ...) and 51 in `src/tests.rt`: numbers such as `0123`, `1.`, `1e+`, `.5`, `NaN`; strings with every escape, raw control bytes, bad `\u`, overlong UTF-8 (`C0 AF`, `E0 80 AF`), a surrogate (`ED A0 80`), code points above U+10FFFF, cut sequences | the spec's machines match RFC 8259 sections 6, 7 and 8.1 and RFC 3629 section 4; a `\u` escape of a lone surrogate is accepted, as the RFC 8259 grammar allows |
| `lifecycle` | `action`, `next`, `served` and `last` are total and equal to their spec; `proofs/Rules.antt` proves, over every phase and event: `answer-complete` and `answer-open` (an answer only for a complete request, only while open), `read-open` (no read once closing), `stays-closed`, `idle-ends`, `done-stays`, `done-quiet`, `last-closes` (the 1,000th request is answered with a close) and `served-bound` | 2 tests that run event sequences | that the server feeds the machine the events that really happened (the I/O loop is unproven) |
| `config` | `parse_line`, `line_end`, `key_is`, `on_line`, `get`, `line_ok` and `check` are total and equal to their spec; a `Pair(ks, kl, vs, vl)` line has `ks + kl` and `vs + vl` within the line | 22 example inputs in `src/tests.rt`: comments, blank lines, spaces and tabs around `=`, first setting wins, and refused lines (no `=`, no value, upper case or `-` in a key, a space in a value, CR) | the spec's machine is the grammar written at the top of `specs/Lib.antt`; the server, not the proof, turns values into an address, a mode and a number |
| `accesslog` | `plain` and `hex` are total and equal to their spec; `push_escaped` appends exactly `specs.escape bytes`; `proofs/Safe.antt` proves `escape-printable`: an escaped field holds only bytes 0x20 to 0x7E and no `"`, so a client cannot end a field or a line | 8 example inputs in `src/tests.rt`, among them a path with LF and a forged second request | `push_line` (the line around the fields) is checked by tests, not proven; the status and length come from the unproven server |
| `paths` | `name_byte`, `step` and `safe` are total and equal to their spec; `proofs/Safe.antt` proves `safe-no-dot-segment` (no `/` is followed by `.`) and `safe-plain-bytes` (every byte is in a list written apart from the machine) | 21 example inputs, among them `/../etc/passwd`, `/a/../../b`, `/.env`, `//etc/passwd`, `/%2e%2e/etc`, a backslash and a NUL | that the folder itself holds no symbolic link leading out of it: the operator chooses the folder |
| `ironwire` | nothing of its own: it builds, type-checks and proves memory-safe like every crate, but states no contract; what it reads (parameters, queries) and writes (status line, fields, length) is done by the proven functions of `router` and `response` | 2 tests in `src/tests.rt` | that the glue passes the right slices; see the code, about 200 lines |
| `server/` | nothing: it is the unproven I/O layer (`server/README.md` lists which steps call proven code); since phase 9 both modes take every decision on a connection from `lifecycle` (a stop only turns the next complete request into one that asks to close); since phase 7 it routes with `dispatch_indexed`, decides persistence with `connection::persistent` and writes every status line and header field with `crates/response` | `scripts/load.sh`: 56 million requests with checked answers, abusive clients, `/health` after each run; `scripts/fuzz.sh`: 4 million mutated requests, every answer checked for framing, no hang, no crash; `scripts/conform.sh`: 42 cases from RFC 9112 and 9110, every MUST met | Rattle's `std::net` and threads, and Linux, behave as documented; which response a handler chooses is only tested |
| `oneconn/` | its own I/O: `#![never_panics]`; `main` is limited to `call_named "read" ∪ call_named "poll" ∪ call_named "clock_gettime" ∪ call_on "write" 1`, which Rattle proves of the code and carries over to the executable; its IO clause `Own Allowed` says that every call is a read of descriptor 0, a write to descriptor 1, a `poll` of one entry for descriptor 0 and `POLLIN`, or `clock_gettime` of `CLOCK_MONOTONIC`, checked of the code only (the limit language cannot name the descriptor of a read or a `poll`); its time limits (10 s quiet, 30 s for a request) never panic on the clock's bytes or the sums; `proofs/Guarantee.antt` pins the verdict's claim; `read_in` reads through `std::os::linux::read`, since `std::io::read` states no limit; `request`, `request_line`, `headers` and `body` state in `specs/Allows.antt` that they do no IO, and the build proves it (also `connection`, `router` and `lifecycle`, whose `compile` alone may allocate) | its answers are constants; no `Host` check; `strace` of a run, `scripts/oneconn-bench.sh` | the runtime's own calls (start, exit), Linux, that the vDSO reads the clock as the system call would, systemd for the socket, the number of processes and the whole life of a connection |
| `ffi/` | nothing: each exported function is unproven glue over proven ones of `request_line`, `request`, `headers`, `body`, `connection`, `router`, `lifecycle` and `response`, and `libironwire_core.so` is a joined library, for which Rattle gives no verdict | through `framework/` | Rattle's adapters between the two calling conventions, its linker, and libc behave as documented; the caller passes valid pointers and lengths, and to `ironwire_dispatch` the index that `ironwire_compile` gave for the same table, which the proof of `dispatch_indexed` requires |
| `framework/` | nothing: it is Rust | `ironwire-core`: the answers for the 120 heads of `corpus/heads/` and for each of their 50,698 prefixes equal native Rattle's, at 65 alignments and right before an unreadable page; for every other function, checksums of its answers for each prefix of 376 corpus files, for the requests of `corpus/routes/` and for 13,200 connection events, equal native Rattle's; calls from Tokio workers, blocking threads and threads with 32 KiB stacks; `scripts/load-core.sh`. `ironwire-web`: its tests send bytes to a connection, cut at every position, and check every limit, time limit and refusal, and that the memory for bodies is bounded and given back after an answer, an error, a panic, a time limit and a client that hangs up, that short requests are answered while long bodies have filled it, that a slow body ends and a steady one does not, and how many connections one address has; `scripts/conform-web.sh`: 42 RFC cases, every MUST met, and 400,000 mutated requests; `scripts/load-web.sh`: 76.8 million requests and 384,000 abusive connections, status and body checked. `ironwire-data` and `examples/`: `scripts/test-data.sh`, tests on a real PostgreSQL (lost connections, a database that is down, services that migrate at once, transactions that are dropped, buyers that race for the last items; for the connections that `&Database` keeps between two statements: statements, transactions and waits that are cancelled at any moment, errors and panics in a handler, statements that change the session, a pool of one connection shared with SeaORM, a server that crashes, a backend that ends, a stop under load, and each protection removed on purpose to see a test fail), the 6,557 checks of `bench/crud/check.py`, and 3.7 million requests whose answers and final state were checked. its SQLite: writers that meet, in one process and in several, time limits, callers that are dropped, a process that is killed five times while it writes, and each protection removed on purpose; no loss of power. `ironwire-mongo`: tests against a real MongoDB 8.3 in a replica set of one server: operators and patterns from a client that stay values, 80 changes of one document at once, transactions that meet, fail and panic, callers that are dropped, time limits, a connection that is cut and one that is silent, and each protection removed on purpose to see a test fail; no TLS, and no change of the primary. `ironwire-jobs`: tests on a real PostgreSQL with ten instances at once, runs that fail, panic, take too long and do not let go of their thread, processes that are killed, a database that goes away, and the days when the clocks change; `ironwire-cache`: many who ask at once, a load whose client leaves, and one that a change overtakes; `ironwire-openapi`: its document against the schema of OpenAPI 3.1 and against the answers of an application; `ironwire-manage`: who may ask, and that it shows no error and no setting it was not told; `ironwire-config`: which value counts, files that make no sense, and that no error shows a value; for these five, too, each protection removed on purpose. `ironwire-redis`: tests against a real Redis 8.12: a connection that is cut and one that is silent, commands that do not end, errors that show no key and no value, many who ask at once, a load that a change in another instance overtakes, and each protection removed on purpose; no TLS, no cluster, and no change of the server. `ironwire-mail`: tests against two real mail servers, which insist on TLS and a password: names, subjects, texts and files with other headers in them, addresses that are none or several, a certificate of somebody else and one for another name, a wrong password, refusals of each kind, 200 mails at once; and against one that is silent, cuts the connection or answers nonsense at each step: nothing is sent twice, the next mail finds no rest of the last one, and no password goes out in plain text; with each protection removed on purpose. `ironwire-websocket`: the 301 cases of the Autobahn test suite that are not about compression; tests with frames that no client may send, messages that are too long whole or in pieces, clients that say nothing, send a message slowly or do not read, pages of other sites, a handler that panics, and a server that stops. **After the 101, the proven connection machine has ended**: frames are read by `tungstenite`, and nothing about them is proven. `ironwire-security`: its tests run a fake identity provider that signs its tokens by hand; tokens that are forged, expired, not yet valid, for another issuer or audience, with another algorithm, with `none`, or signed by HMAC with the public key are refused, and so are tokens that are bound to a key of their sender, and those about which the issuer says so, or says something for another audience; a token that its issuer took back is refused as soon as the time for its answers is over; an issuer that gives no answer is a 503; one address that sends 200 made-up tokens at a time does not keep others from having theirs checked; and refused are sign-ins with a missing, wrong or used `state` or `nonce`; a sign-in that is not finished or that the provider refuses leaves nothing in the store, and its cookie is refused if it was changed or made with another key or for another client; one sign-in survives a provider that is away for a moment, and cannot be used to send it many codes; one address that sends 800 made-up codes at a time does not keep others from signing in; on a real PostgreSQL, several instances share their sessions, a sign-out at one counts at the others, of 12 requests at once with the same `state` exactly one gets in, sessions end by the clock of the database, a database that is away is a 503 and not a sign-out, and neither the table nor the log has an ID, a state or a token that can be read; the same on a real Redis, but for the log; a sign-in that began at one of several providers does not end at another; a provider ends the sessions that it names, also one that is about to begin, and 20 other tokens end none; the access token of a user is renewed once, whatever number of requests and instances ask, is not lost if the client hangs up or the store fails for a moment, is asked for once a second if the provider is away, and brings back no session that has ended; `scripts/test-keycloak.sh` does all of the sign-in with a real Keycloak; keys rotate; no token, code or secret is in the log at the level `trace`. `ironwire-client`: its tests call a service that is late, silent, busy, broken or gone; only requests that are safe to repeat are, the breaker opens and closes, `Authorization` reaches only the services on the list, and no other after a redirect, and a value in a path stays one segment of it. `ironwire-messaging`: its tests on a real PostgreSQL and a real NATS cover events that are undone, sent twice, that fail, panic, hang, are given up or are too long for NATS, and a NATS or a database that is away, killed, or has lost everything; in `examples/shop`, two services and NATS are killed 15 times while clients order, and then every order in one database is in the other exactly once; with the feature `rabbitmq`, its tests on a real RabbitMQ cover events that fail, are given up, come twice, are too long or find a full queue, a line that is cut again and again, a queue that is deleted, and TLS with a wrong certificate or name; a server that is killed was tried by hand. `ironwire-telemetry`: a collector in its tests gets one trace for both services, and no query of a URL. `starter/`: `scripts/test-guide.sh` runs every command of `docs/getting-started.md` from a clean clone, with the core built before, and checks the answers that the container does not run as root, and that the user of the application can use no other database | rustc and Tokio; for sign-in, **which has had no outside security review**, that `jsonwebtoken`, `openidconnect` and `aws-lc-rs` check signatures and claims, that AES-256-GCM-SIV of `aws-lc-rs` hides and protects the cookie of a sign-in, that `SESSION_KEYS` stay secret, that an issuer which is asked about a token says the truth, that nobody else can write to the table `ironwire_sessions` or to the keys in Redis, that a Redis with sessions keeps what it has, that rustls and the certificates of the system tell who the provider is, and that the clock is right; for calls to other services, that `reqwest` and `hyper` read answers and follow the redirect rule as they say; for events, that NATS keeps what it has acknowledged (it answers before the disk has it, so a machine without power can lose the last ones), that RabbitMQ does so too (it forgot what was in a queue when it was killed in the second after it had made that queue) and that `lapin` speaks its protocol as it says, and that a handler does its work in the transaction that it gets; that `opentelemetry` sends what it is given; for data, SeaORM, SQLx and PostgreSQL: that values travel as bound parameters, and that a transaction is all or nothing, is their work, which we only tested; with the feature `sqlite`, SQLite, which is C, and that the disk keeps what it says it has; that what a job asked another service to do is over once the job was stopped, which we cannot see; that Redis runs a script as a whole; that `lettre` writes mails and speaks SMTP as it says; that the driver of MongoDB, whose operations we let run to their end as it asks, keeps its connections clean; that a statement of SQLx which returned without an error has read its whole answer; that a statement which begins with `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `VALUES` or `WITH` does not change its session, which one that calls `set_config` or `pg_advisory_lock` does; that both sides declare the same structs and functions (the wrapper checks the ranges of an answer, and panics on an impossible one); `RouteTable` keeps a table and its index together. In `ironwire-web`, that the loop gives `lifecycle` the events that really happened, and slices a request where the parsers say; these parts have no proven counterpart: how the data of chunks is joined and trailers are skipped, the check of `Host`, the framing of a streamed response, percent-decoding and typed parameters, JSON (`serde_json`), time limits; and the crates it depends on (`framework/Cargo.lock`) |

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

- Stack or heap exhaustion is not ruled out: a proof says what happens if
  the program does not run out of memory or stack (see below).
- Timing: there is no constant-time guarantee.
- Performance is measured, never proven.
- Anything in `bench/`, and any future network layer, is unproven code.
- Calls across `ffi/`. The theorems are about the Rattle crates; they say
  nothing of the same code called from Rust. There, a bug in unsafe
  foreign code anywhere in the process can break it.

## Known Rattle limitations, and what Ironwire does about them

Rattle is a research preview, and a public critique (December 2026) listed
some of its weak points. Here is each one as it applies to Ironwire, with
what we checked on Rattle commit `3237c14`.

- **Running out of memory or stack.** Rattle's guarantees assume the
  program does not run out of memory or stack: a program that aborts at
  once, for example by asking for `usize::MAX` bytes, satisfies any
  contract, because the proof only says what happens if it does not stop.
  So a proven Ironwire function either returns the proven answer or the
  process stops; it never returns a wrong one. The parsers, the body
  decoder and `dispatch_indexed` allocate nothing and do not recurse; only
  `router::compile` allocates (one `Vec`, four numbers per route, built
  once at start). The server's buffers are bounded (64 KiB per
  connection, 4,096 connections per worker in `epoll` mode).
- **Patterns that silently match everything.** The critique says that a
  mistyped literal (`1u8`), a constant (`LIMIT`) or `n+1` in a pattern can
  become a new variable that matches anything, with no warning. What we
  found:
  - in Rattle code, a constant such as `LIMIT` and a suffixed literal such
    as `1u8` compare as in Rust (we tested both); a lone lowercase name
    such as `limit` does bind everything, and Rattle prints no warning,
    not even for the arms after it that can never run;
  - in AnTT specifications, a constructor name that is not in scope (such
    as `zero` without its import) is an **error** that stops the build
    ("names no constructor here, so it is a variable"), not a hidden
    warning.
  We read every `match` and `matches!` in `crates/`, `server/` and
  `bench/`: the only arms that bind everything are two `other => other`
  arms that are meant to. `scripts/check_patterns.sh` fails on any arm
  that is a lone lowercase name unless its line says `// catch-all:`, so a
  new one cannot slip in unnoticed. And in proven code such a mistake
  would usually also break a proof or a test, since the code would no
  longer match its spec.
- **The cost of proofs.** In Rattle's own `exprc` example, proofs are about
  ten times longer than the code. In Ironwire they are not: about 1,130
  lines of code, 750 of specification and 930 of proof across the five
  proven crates (see `docs/findings.md`). The specs restate the RFCs, not
  the code, so writing the logic twice is the point rather than waste.
- **`println!` and other I/O lose the guarantees.** A function that prints
  or uses sockets must be `#[unconfined]`, and is not covered by the
  proofs. In Ironwire, only `server/` and `bench/` are unconfined; every
  proven crate is pure (bytes in, answer out), and the server only calls
  them. `oneconn/` shows the other way: its I/O goes through
  calls whose contracts name the system call, so its `main` is confined
  and proven to make only reads, waits and clock readings for descriptor
  0 and writes to descriptor 1.
- **Build time.** Building the Rattle toolchain takes hours, and the
  toolchain binary itself is not covered by a theorem: the compiler is
  trusted, as listed above. The prebuilt toolchain of segments.rs
  (`docs/setup.md`) adds nothing to that trust as long as its compiler's
  SHA-256 is the one our bootstrap made (`f33002fb…`), which the steps
  there check; leave out `--define checked=take`, or the recorded results
  of Rattle's logic and standard library in its bundle are taken without
  being checked again.

## Rules for this file

- A property moves to "Proven" only when `bazel build` checks it with no
  admitted proof and no added axiom.
- Every "Assumed" entry names what would have to fail for the guarantee to
  break.

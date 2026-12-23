# Ironwire

Formally verified building blocks for backends, written in
[Rattle](https://github.com/anthropics/rattle).

> **Research project. Not for production.** Ironwire is an experiment. It is
> built on Rattle, Anthropic's research-preview language, which is not
> maintained, not security audited and has known holes. Ironwire is an
> independent project and is **not affiliated with or endorsed by Anthropic**.

## Why

Parsers are where backends meet hostile bytes. Ironwire explores whether
those parts can come with machine-checked proofs (no out-of-bounds access,
no undefined behaviour, no panic, and exact agreement with a written
specification) while staying close to the speed of hand-tuned Rust.

The goal is correctness first. Benchmarks exist to measure what the
guarantees cost, not to win a race.

### Research questions

1. Is the proven version as fast as an equivalent Rust implementation, and
   if not, what does the proof cost?
2. Do the proofs catch bugs that tests and fuzzing miss?
3. Can these blocks serve as the base of a future backend engine?

The answers so far, with their evidence and limits:
[docs/findings.md](docs/findings.md).

## What is proven

**The whole request line.** `parse_request_line` is proven total and equal
to its specification, including the 8 KiB limit, and every position it
returns is proven to be inside the buffer. A line that is complete or
invalid is proven to stay so whatever bytes follow, and a partial line is
proven to be the start of a complete one (ignoring the 8 KiB limit: near
the limit, a partial line may only be able to end as too long).

**Header fields.** `parse_field` (one line) and `parse_block` (lines until
the empty line, at most 100 fields and 16 KiB) are proven total and equal to
their specification, with every position inside the buffer. A block that is
complete or invalid is proven to stay so whatever bytes follow.

**The whole request head.** `parse_head` reads the request line, then the
header block, and is proven total, equal to its specification, in bounds,
and stable once decided. A full GET request is parsed by proven code end to
end.

**No ambiguous request.** `framing` decides how a body is framed from the
headers, and is proven to accept a length or `chunked` only when the request
has exactly one framing field: requests that could be read two ways, the
basis of request smuggling, are always rejected. Chunked bodies are read by
proven code too, chunk extensions included: they are skipped as RFC 9112
asks, but only as visible bytes up to CRLF, so a bare CR or LF hidden in
one (a known smuggling trick) is refused. `parse_request` reads a whole
request, head and body, and says where the next one starts.

This table is the heart of the project. It is updated with every module,
and a row only says "proven" once `bazel build` has checked the proof.

| Module | Status | Proven | Only tested | Assumed |
|---|---|---|---|---|
| `request_line` | line parsed, 4 contracts (the 4th without the limit) | `parse_request_line`: total, equal to the spec, positions in bounds, a decided answer never changes, a partial line can be finished; `path_len` equal to the spec | 38 tests: 72 hand-written inputs, 205 corpus files, 4,240 prefixes | Rattle front end, x86-64 Linux model, the spec |
| `headers` | field lines and the block parsed (milestone 2) | `parse_field` and `parse_block`: total, equal to the spec (limits included), positions in bounds, a decided answer never changes; the SIMD fast path gives the byte loop's answer | 14 tests (79 inputs) | Rattle front end, x86-64 Linux model, the spec |
| `request` | whole requests parsed, head and body | `parse_head`: total, equal to the spec, positions in bounds, a decided answer never changes; `parse_request`: total, equal to the spec, in bounds, `Transfer-Encoding` refused in HTTP/1.0 | 22 tests: 35 hand-written inputs, 120 corpus heads, 31,941 prefixes | Rattle front end, x86-64 Linux model, the specs |
| `body` | framing decided, chunked bodies read (the gate of phase 3) | `parse_length`: total, equal to the spec, at most 10^18 - 1, no overflow; `framing`: total, equal to the spec, and `Sized`/`Chunked` only with exactly one framing field (no smuggling by CL.TE, TE.CL, CL.CL or TE.TE); `chunk_size` and `parse_chunked`: total, equal to the spec, in bounds, no overflow; chunk extensions skipped only as VCHAR, SP and HTAB up to CRLF (no bare CR or LF), at most 4 KiB per line | 10 tests (98 inputs) | Rattle front end, x86-64 Linux model, the spec |
| `router` | route table with parameters, checked parameters (milestone 4) | `match_route`, `param` and `dispatch`: total, equal to the spec, parameters and patterns inside their buffers, 405 told apart from 404; `parse_number` and `check_value`: no overflow, bad escapes, NUL and `%2F` in a segment refused; `query_value`: total, equal to the spec, in bounds; `dispatch_indexed` with the index of `compile` gives exactly `dispatch`'s answer | 10 tests (92 inputs) | Rattle front end, x86-64 Linux model, the spec |
| `response` | writing responses: header fields, status line, `Content-Length` (phase 7) | `push_status` writes `HTTP/1.1` and a code from 100 to 599 with a safe reason; `push_content_length` writes the length in decimal, and `body::parse_length` is proven to read it back as the same number; `push_field` writes `name: value` CRLF only if `field_ok` allows it, else writes nothing; the round trip: what it writes, `headers::parse_field` reads back as exactly that name and value (so no CR, LF or other field can be injected); `put_all`, `put_decimal`, `put_status`, `put_field` and `put_content_length` write the same bytes into a fixed buffer, with no heap, if they fit, total and proven to do no IO | 9 tests (51 inputs) | Rattle front end, x86-64 Linux model, the header and body specs |
| `connection` | keep the connection open or close it (phase 7) | `persistent`: the rule of RFC 9112 section 9.3 from the version and the `Connection` fields (`close`, `keep-alive`, any case, in a list); total, equal to the spec | 2 tests (20 inputs) | Rattle front end, x86-64 Linux model, the spec |
| `json` | JSON validation, phase 8 | `valid`: total, equal to the spec, which writes the grammar of RFC 8259 (and strict UTF-8, RFC 3629) as machines over bytes, with nesting limited to 32; `number` and `string` likewise, with lengths inside the buffer | 6 tests (93 inputs) | Rattle front end, x86-64 Linux model, the spec |
| `lifecycle` | what a connection does next, phase 9 | `action`, `next`, `served`: total, equal to a state machine whose rules are proven theorems: an answer only for a complete request on an open connection; nothing read or answered once the last answer is queued; the time limit always ends the connection; at most 1,000 requests per connection, the last answered with a close | 2 tests | Rattle front end, x86-64 Linux model, the spec |
| `config` | the server's configuration file, phase 9 | `parse_line`, `get`, `check`: total, equal to the spec, which writes the format (`key = value`, comments, blank lines) as a machine over bytes; key and value positions are proven inside the line | 2 tests (22 inputs) | Rattle front end, x86-64 Linux model, the spec |
| `accesslog` | access log lines, phase 9 | `push_escaped`: appends exactly the spec's escaping, and `escape-printable` proves every escaped field printable ASCII with no quote (no LF, no CR: no log injection) | 2 tests | Rattle front end, x86-64 Linux model, the spec |
| `paths` | which request paths may name a file under a folder, phase 12 | `safe`: total, equal to the spec; `safe-no-dot-segment` and `safe-plain-bytes` prove that a safe path has no `/.` (so no `.` or `..` segment, no hidden file) and only letters, digits, `.`, `-`, `_` and `/` | 2 tests (21 inputs) | Rattle front end, x86-64 Linux model, the spec |
| `ironwire` | the handler API: `Request` and `Response` (phase 7) | not proven itself: thin glue over `router` (parameters, queries) and `response` (every byte written); `header` refuses a field that `push_field` refuses, and `write` falls back to 500 for a bad status or type | 2 tests | the crates it calls |
| `server/` (not a crate) | experimental server (milestone 5) | **nothing**: the socket loop, threads and handlers are unproven; they call the proven crates above | `scripts/load.sh`: 56 million requests checked, abusive clients; `scripts/fuzz.sh`: 4 million mutated requests; `scripts/conform.sh`: 42 RFC cases, every MUST met | Rattle's `std::net` and threads, Linux |
| `oneconn/` (not a crate) | a server for one connection on descriptors 0 and 1, one process per connection (systemd `Accept=yes`) | **its own I/O**: never panics; its system calls are reads, `poll`, clock readings and writes to descriptor 1 (a limit on `main`, which Rattle carries over to the executable), and every read and `poll` is of descriptor 0 and every clock the monotonic one (an IO clause); it closes a connection quiet for 10 s and answers `408` to a request not complete 30 s after its first byte; requests read by `parse_request`, routed by `router::dispatch`, and the connection driven by `lifecycle`; `/users/:id` answered with a JSON body written by `response`'s proven fixed-buffer writers; the claim is pinned in `proofs/Guarantee.antt` | no heap; `strace`; `scripts/oneconn-bench.sh`: as fast as `server/` with keep-alive, 10 to 30 times slower with a connection per request | Rattle's runtime (its start and exit calls), Linux and its clock (read in the vDSO), systemd for sockets and the whole life of a connection |
| `ffi/` (not a crate) | the parsers, the router, the connection machine and the response writers as a shared library, for Rust | **nothing**: the exported functions are glue, and the joined library has no verdict | through `framework/`, below | Rattle's FFI adapters and linker, libc |
| `framework/` (Rust, not a crate) | safe Rust calls to that library (`ironwire-core`), and a web framework on Tokio on top of it (`ironwire-web`, tested through `ironwire-test`), with PostgreSQL or SQLite (`ironwire-data`), MongoDB (`ironwire-mongo`), search (`ironwire-search`), sign-in (`ironwire-security`, and `ironwire-ldap` with an LDAP directory, no outside security review), HTTP calls (`ironwire-client`) and events (`ironwire-messaging`) between services, traces and metrics (`ironwire-telemetry`), OpenAPI documents (`ironwire-openapi`), HTML pages (`ironwire-html`), GraphQL (`ironwire-graphql`), health and metrics on an address of their own (`ironwire-manage`), files of settings (`ironwire-config`), scheduled jobs (`ironwire-jobs`), long work in parts (`ironwire-batch`), a cache (`ironwire-cache`), Redis (`ironwire-redis`), e-mail (`ironwire-mail`), WebSocket (`ironwire-websocket`), and sample applications (`examples/`) | **nothing** | every function of the library agrees with native Rattle on the corpus (376 files and all their prefixes, 200 routed requests, 13,200 connection events); `ironwire-web`: tests on the bytes of a connection, the RFC cases of `scripts/conform.sh`, 400,000 mutated requests; `scripts/load-core.sh` and `scripts/load-web.sh`: over 200 million requests checked, abusive clients; `ironwire-data`: tests and 3.7 million checked requests on a real PostgreSQL (`scripts/test-data.sh`), with requests cancelled at any moment, a server that crashes, and a check that nothing of one request reaches another; `ironwire-mongo`: tests on a real MongoDB, cut off and silent; `ironwire-redis`: the same on a real Redis; `ironwire-mail`: tests on two real mail servers that deliver nothing, and against one that misbehaves; `ironwire-security`: tests against a fake identity provider, and a real Keycloak; `ironwire-client`: tests against a service that fails in every way it can; `ironwire-messaging`: two services and a real NATS that are killed 15 times under load, with no accepted order lost or counted twice; with RabbitMQ and Kafka, tests on real servers, one of each and never a cluster, that go away and come back, but not that load; SQLite in `ironwire-data`: writers that meet in one process and in several, and a process that is killed five times while it writes, but no loss of power; `ironwire-websocket`: the 301 cases of the Autobahn test suite that are not about compression, which it does not have; `ironwire-jobs`: instances that are killed and a PostgreSQL that goes away; `ironwire-openapi`: its document against the schema of OpenAPI; `ironwire-search`: tests on a real OpenSearch and a real Elasticsearch, one server of each; `ironwire-ldap`: tests on a real OpenLDAP, also with one address that keeps 200 sign-ins waiting, and none on Active Directory; `ironwire-html`: text that tries to be markup, and by hand a browser that runs no script and sends no form that a client has put into a page; `ironwire-graphql`: queries that are too deep, too wide, too long or endless; `ironwire-batch`: a real PostgreSQL, and a process that is killed again and again in the middle of its work | rustc, Tokio, SeaORM, SQLx, PostgreSQL, the drivers of MongoDB and Redis, `jsonwebtoken`, `openidconnect`, aws-lc, `reqwest`, NATS and `async-nats`, RabbitMQ and `lapin`, Kafka and `rdkafka` (with `librdkafka` and OpenSSL, both C), SQLite (C), `tokio-tungstenite`, OpenTelemetry, `schemars`, `prometheus`, `lettre`, `toml`, `croner`, `jiff`, `moka`, `async-graphql`, `askama`, `ldap3`, OpenSearch or Elasticsearch and the `opensearch` client, everything `ffi/` assumes |

A proof only covers what its specification says. If the specification is
wrong, the proven code is wrong too. Read the spec in
`crates/<module>/specs/` before relying on a guarantee. The full boundary
between proven, tested and assumed is in [docs/trust.md](docs/trust.md),
with the [known Rattle limitations](docs/trust.md#known-rattle-limitations-and-what-ironwire-does-about-them)
and how Ironwire handles each. Each proven module also has a
[guarantee card](docs/cards/README.md), written by `scripts/cards.py` from
the sources and the build: every contract word for word, what it may do
besides computing, its axioms (none) and the compiler that checked it.

## The framework

`framework/` is a backend framework in Rust, on Tokio, around the proven core:
the core decides where a request ends, which route it goes to, whether the
connection stays open and what may be in the head of a response. **The
framework itself is unproven**, like every crate that it depends on, and
it has no release of its own yet.

```rust
use ironwire_web::{AppError, Config, Json, Path, Router, Server, State, get};

#[derive(Clone)]
struct Greeting(&'static str);

async fn hello(State(greeting): State<Greeting>, Path(name): Path<String>) -> Result<Json<String>, AppError> {
    if name == "nobody" {
        return Err(AppError::not_found());
    }
    Ok(Json(format!("{} {name}", greeting.0)))
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let app = Router::new().route("/hello/:name", get(hello)).with_state(Greeting("Hello"));
    Server::new(app, Config::from_env()?).run().await
}
```

| Crate | What it is for |
|---|---|
| `ironwire-core` | safe Rust calls to the proven crates |
| `ironwire-web` | server, routes, typed arguments, validation, middleware, errors, health checks; limits on memory, slow clients and connections of one address; safe headers for browsers; HTTPS, if you ask for it |
| `ironwire-data` | PostgreSQL with SeaORM and SQLx: pool, repositories, transactions, migrations; the same with SQLite, in one file, for one instance |
| `ironwire-mongo` | MongoDB with the official driver: repositories, filters in which a value is only a value, transactions |
| `ironwire-search` | full text search with OpenSearch or Elasticsearch: what somebody typed is only words, and a result is whole or an error |
| `ironwire-security` | access tokens (JWT, or checked by their issuer), roles and scopes, sign-in and sign-out with OpenID Connect at one or several providers, tested with Keycloak, where a sign-in keeps nothing until it is finished and one client cannot hold it up for the others, access tokens of users that renew themselves, once for all requests that need them, sessions in memory, in PostgreSQL or in Redis, CORS; **no outside security review** |
| `ironwire-ldap` | sign-in with the users and groups of an LDAP directory; **no outside security review** |
| `ironwire-client` | HTTP calls to other services: time limits, retries, a circuit breaker |
| `ironwire-messaging` | events between services with NATS JetStream, RabbitMQ or Kafka: none lost, none applied twice, and one that is too long does not hold up the others |
| `ironwire-mail` | e-mail over SMTP, encrypted; text of a client makes no other header or recipient |
| `ironwire-websocket` | WebSocket, with limits of size and time; pages of other sites are refused |
| `ironwire-telemetry` | traces across services and metrics, with OpenTelemetry |
| `ironwire-openapi` | an OpenAPI document and a page to read it, made from the routes and types |
| `ironwire-html` | pages from templates that are checked when they are compiled, where text of a client stays text; forms |
| `ironwire-graphql` | GraphQL, with limits on what a query can cost |
| `ironwire-jobs` | jobs at certain times, each on one of several instances, with PostgreSQL |
| `ironwire-batch` | long work in small parts, such as an import: each part counts once, and after a crash it goes on where it stopped |
| `ironwire-config` | settings from files, with profiles, below the environment |
| `ironwire-manage` | health in detail, information and metrics, on an address of their own |
| `ironwire-cache` | values in memory, with limits, each loaded once however many ask |
| `ironwire-redis` | Redis: a connection that comes back by itself, and a cache that all instances share |
| `ironwire-test` | a client that tests an application without a network |

What there is for each starter of Spring Boot, and what is planned:
[the table in the roadmap](ROADMAP.md#modules-of-spring-boot).

**To start a service of your own**, with a database, tests and a container
image: [docs/getting-started.md](docs/getting-started.md). In short, once the
core is built:

    scripts/new-app.sh ../notes && cd ../notes
    docker compose up --wait db && set -a && . ./.env && set +a
    cargo test && cargo run

The sample application, `framework/examples/crud`, needs Docker for its
PostgreSQL and, once, Bazel and Rattle for the core:

    scripts/build-core.sh         # the proven core as a shared library
    scripts/postgres.sh start     # a container on 127.0.0.1
    cd framework
    (. ./.postgres.env && DATABASE_URL=$TEST_DATABASE_URL cargo run --release -p crud)
    curl http://127.0.0.1:8080/items      # in another terminal

`framework/examples/shop` is two services that call each other and share
events: see [framework/README.md](framework/README.md#two-services).

Speed, on 12 threads shared with the load generator, with every answer checked:
about 500,000 small requests per second without a database, which is **about
half of what the experimental Rattle server does (920,000), for nearly twice the
processor time** (11.0 against 6.8 us per request). The sample application
answers about 25,000 requests per second, about half of them writes, but only
761 when PostgreSQL waits for this machine's slow disk at each commit. See
[docs/benchmarks.md](docs/benchmarks.md), and
[framework/README.md](framework/README.md) for how to use all of it.

## Status

The proven HTTP core is complete for HTTP/1.1 requests: the request line
(`v0.1.0`), the head (`v0.2.0`), the body with no ambiguous request
accepted (`v0.3.0`) and the router (`v0.4.0`). Milestone 5 (`v0.5.0`)
added an experimental server (`server/`) that runs the proven crates
behind a real socket. Its I/O loop is not proven and is kept apart; what
it does to the bytes (parsing, framing, routing, parameter checks) is.
Under local load it answers with no wrong answer and keeps answering after
abusive clients; a mutation fuzzer and 42 conformance cases from RFC 9112
and RFC 9110 check it too. It meets every MUST of those cases; two lesser
points are left, and documented (see [docs/benchmarks.md](docs/benchmarks.md)).
Phase 6 (`v0.7.0`) made it fast: an `epoll` mode, SIMD in the header
parser and the router, and a proven route index (65 ns per request, 51 ns
since segments are compared in one pass); the
three research questions are written up in [docs/findings.md](docs/findings.md).
Phase 7 (`v0.8.0`) gives it a handler API: responses are written by proven
code (no header injection, lengths that read back as written), the
`Connection` rule of RFC 9112 is proven, and the demo application
(`server/src/app.rt`) uses only `Request` and `Response` from
`crates/ironwire`. Phase 8 adds proven JSON validation, and phase 9
(`v0.9.0`) a sturdy server: a proven connection state machine, a
configuration file, an access log and a graceful stop. [`oneconn/`](oneconn/README.md) is the first
program whose own I/O is proven: it serves one connection on descriptors 0
and 1, routes it, follows the proven connection machine, writes answers with a
body that changes through proven writers into a fixed buffer, never panics,
makes no system call but reads, waits and clock readings for descriptor 0
and writes to descriptor 1, and ends a quiet or slow client by itself. Phase 12 (`v0.12.0`) adds a
container image behind HTTPS, static files behind a proven path check,
metrics and CORS. The database, sign-in, request validation and a sample
application are built in Rust around the proven core, in
[`framework/`](#the-framework), with HTTP calls, events and traces between
services, and a starter for new applications: the six steps that were planned
are done. Since then it has grown by optional modules, one for each kind of
work that Spring Boot has a starter for: MongoDB, SQLite, Redis, RabbitMQ and
Kafka, e-mail, WebSocket, OpenAPI documents, scheduled jobs, a cache, files of
settings and a management address. They are tested against the real services,
and as unproven as the rest of the framework;
[the table in the roadmap](ROADMAP.md#modules-of-spring-boot) says which are
done and which are only planned. Neither the framework nor its dependencies
have had an outside review. See [ROADMAP.md](ROADMAP.md). What comes next
is in its [backlog](ROADMAP.md#backlog).

## Repository layout

See [docs/architecture.md](docs/architecture.md). In short: proven Rattle
crates live in `crates/` (`crates/ironwire`, the handler API, is thin
unproven glue over them), the unproven server lives in `server/`, the
unproven C interface and the Rust code that calls it in `ffi/` and `framework/`,
unproven comparison code lives in `bench/`, and they never mix.
[`deploy/`](deploy/README.md) runs the server in a container behind
Caddy for HTTPS.

## Build

Building requires x86-64 Linux with AVX2, 16 GiB RAM, Bazelisk installed as
`bazel`, and a Rattle toolchain: built from source (hours), or the prebuilt
one of segments.rs, whose compiler we checked is byte-identical to our
bootstrap's and passes every Ironwire proof (minutes; see
[docs/setup.md](docs/setup.md)). Point Bazel at it in `user.bazelrc` (copy
`user.bazelrc.example`), then:

    bazel build //crates/...         # compile AND check every proof

    bazel test  //crates/...

Step-by-step instructions are in [docs/setup.md](docs/setup.md).

## Benchmarks

On whole request heads (line and headers), the same work for both, the
proven Rattle parser takes about 74 ns per head and Rust's
[httparse](https://github.com/seanmonstar/httparse) about 158 ns: **the
proven parser is about twice as fast**, since it skips header values 16
bytes at a time with SIMD, a step that is proven too. (Before SIMD it was
about 4% slower.) On request lines alone the Rattle
parser is faster, but httparse does more work there, so that comparison
says little. Method, raw numbers and every caveat:
[docs/benchmarks.md](docs/benchmarks.md). On chunked bodies, the proven
decoder takes about 42 ns per body and a loop over httparse's
`parse_chunk_size` about 40 ns (6% slower). The proven router, with
an index of its table built once and each segment compared in one pass,
takes about 51 ns per request on 25 routes, against 24 ns for matchit (2.2
times slower; it started at 349 ns). The experimental server answers
about 700,000 to 1,000,000 small requests per second on loopback, with the
load generator on the same machine. Run
`scripts/bench.sh ROUNDS MODE` with `head`, `chunked` or `route` to
reproduce.

**Against other stacks.** The same small CRUD service over PostgreSQL,
written in five stacks, each on one CPU core (requests per second, medians
of three rounds):

| | Ironwire | Go | Node (Fastify) | Spring Boot | Python (FastAPI) |
|---|---|---|---|---|---|
| no database | 77,846 | 39,757 | 33,447 | 30,113 | 8,562 |
| read one item | 19,498 | 19,458 | 15,409 | 12,230 | 3,540 |
| create one item | 19,767 | 18,579 | 12,587 | 10,029 | 2,835 |
| start | 22 ms | 33 ms | 0.29 s | 6.8 s | 0.37 s |
| memory after load | 8 MiB | 19 MiB | 104 MiB | 285 MiB | 55 MiB |

With a database, Ironwire and Go are level: the gaps are smaller than
Ironwire's own spread between rounds. In an earlier run Go was 18% to 26% ahead; since then, a
plain SQL statement of `ironwire-data` costs one round trip to PostgreSQL
instead of two
([before and after](docs/benchmarks.md#2026-12-22-ironwire-data-one-round-trip-per-statement)).
SeaORM and transactions do not gain from that. Most of the Ironwire service
is unproven Rust (Tokio, SQLx), so this compares whole stacks and does not
say what the proofs cost. It ran on a shared virtual machine, where rounds of
one application differed by up to 71%. Run it with `bench/crud/run.py`;
method and caveats: [docs/benchmarks.md](docs/benchmarks.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Apache-2.0, see [LICENSE](LICENSE). Uses Rattle (Apache-2.0, Copyright 2026
Anthropic PBC), see [NOTICE](NOTICE).

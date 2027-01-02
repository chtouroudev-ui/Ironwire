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
| 8 | JSON | Proven JSON document validator, with limits. | Done: `valid` proven total and equal to its spec (`crates/json`). A proven reader and writer are paused |
| 9 | A sturdy server | Proven connection state machine; for the framework, a Tokio server in Rust on the proven core, with config, logs and graceful shutdown. | Rattle server done (`v0.9.0`): load and abuse tests pass with 0 wrong answers. Rust server: done (framework step 2) |
| 10 | Database | PostgreSQL from Rust: SQLx and SeaORM, connection pool, repositories, migrations. | Done (framework step 3): a CRUD app passes its tests against a real PostgreSQL, and under load |
| 11 | Authentication | Signed tokens, sign-in at an OpenID Connect provider, sessions and roles, from maintained Rust crates. | Done (framework step 4): tests against a fake provider. No outside security review |
| 12 | Deployment and the rest | HTTPS through a reverse proxy, CORS, static files, metrics, packaging; what a microservice needs. | The sample app runs behind HTTPS from one documented setup |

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
   limits on chunk sizes and on the total. (Done: sizes below 2^64,
   extensions skipped strictly; the total is left to the server's own limit.)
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
   request, then 51 ns with segments compared in one pass; matchit 24 ns.)
4. The public write-up of the three research questions. (Done:
   `docs/findings.md`.)

## Toward a backend framework (phases 7 to 12)

The goal from phase 7 on is a backend framework that people can use for
real work: routes, JSON, a database and sign-in, on a proven core, and
fast.
Rattle is a research preview today, not supported for production use, and
has no TLS, cryptography or database libraries. So the framework has two
parts, decided on 2026-12-21:

- **The proven core stays in Rattle** (`crates/`): the parsers, the router,
  the response writers and the connection state machine. What decides where
  a request ends, where it goes and what a response's head says is proven.
- **The rest is Rust** (`framework/`), on Tokio, SQLx, SeaORM and other
  maintained crates, and calls the core through a shared library (`ffi/`).
  None of it is proven, and neither is the call.

This plan says for each phase what is proven, what stays unproven, and what
has to be trusted. `docs/trust.md` keeps that line up to date as each phase
lands.

Steps of the Rust part, each with its own gate:

0. Can Tokio call the core safely? Done: yes. No wrong answer in 128
   million requests, and about 15 ns per call (`docs/benchmarks.md`).
1. `ffi/` and `framework/ironwire-core`: everything `server/` uses. Done:
   it agrees with native Rattle on the whole corpus.
2. `framework/ironwire-web` and `ironwire-test`: the server, extractors,
   middleware, errors as `application/problem+json`, and a test client.
   Gate: a load test with abusive clients and 0 wrong answers.
3. `framework/ironwire-data`: PostgreSQL. Gate: a CRUD app passes its tests
   against a real database, and under load.
4. `framework/ironwire-security`: sign-in (phase 11). Gate: every forged,
   expired or replayed token is refused, and none is in the log. Done, with
   no outside security review.
5. Microservices (phase 12): `framework/ironwire-client` (HTTP calls),
   `ironwire-messaging` (events, with NATS JetStream), `ironwire-telemetry`
   (traces and metrics, with OpenTelemetry), and `examples/shop`, two services.
   Gate: to kill a service or the message server in the middle of work loses
   no accepted event and applies none twice. Done.
6. `framework/starter`, `docs/getting-started.md` and a container image that
   does not run as root. Gate: from a clean clone with the core built, the
   guide, followed as written, gives a running and tested service. Done
   (`scripts/test-guide.sh`).

`server/`, the experimental server in Rattle, stays as the comparison.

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
- The phase ends here. **Paused:** a proven reader (values as offsets into
  the buffer) and a proven writer with a round trip theorem. The framework
  reads and writes JSON with `serde_json`, which is not proven.

### Phase 9: a sturdy server (Rattle server done, `v0.9.0`)

- **Connection state machine:** done (`crates/lifecycle`), proven, and
  used by both server modes; see below for what it states.
- **Configuration file:** done (`crates/config`, `server --config`):
  address, mode, workers, access log, idle time limit, static folder,
  metrics, CORS origin.
- **Access log:** done (`crates/accesslog`, `access_log = on`): escaped
  fields, proven free of LF, CR and quotes; request IDs; refused requests
  (400, 413) logged too.
- **Graceful stop:** done (SIGTERM, SIGINT; `GET /ready` answers 503
  while stopping), in both modes.
- **Unproven, documented:** the socket calls themselves and the timers.
- **A proven server for one connection:** done (`oneconn/`). It serves
  descriptors 0 and 1 (systemd `Accept=yes`), and its build proves that it
  never panics and makes no system call but reads and writes to descriptor
  1. It routes with `router::dispatch` and follows `lifecycle`, all
  proven; its answers are constants, and answers whose body changes,
  written by `response` with no heap, are next. It costs a process per connection, so it suits
  keep-alive clients (see docs/benchmarks.md).
- **In the framework**, these are Rust (`framework/ironwire-web`):
  settings from environment variables, logs with request IDs, time limits,
  graceful shutdown, health and readiness routes. The connection state
  machine and the limits of the parsers stay proven.

### Phase 10: database

In Rust, in `framework/ironwire-data`; none of it is proven. A PostgreSQL
client in Rattle, the earlier plan, is dropped: it would need SCRAM and TLS,
which Rattle does not have.

- **SQLx** for the connections and plain SQL, **SeaORM** for entities,
  transactions and migrations.
- **MongoDB** in a crate of its own, `framework/ironwire-mongo`, with the official
  driver: done.
- **Repositories:** find, save and delete by ID for an entity, without
  hiding SeaORM.
- **Parameters only:** values go to the database as bind parameters, never
  pasted into the text of a query.
- **Pool:** a fixed number of connections shared by all requests, with time
  limits.

### Phase 11: authentication

In Rust, with maintained and reviewed crates; writing cryptography in Rattle,
the earlier plan, is dropped.

- **Signed tokens** for APIs: done (`framework/ironwire-security`): JWT with a
  fixed list of algorithms, and the keys of the issuer, which can rotate.
- **Scopes and introspection** (RFC 7662): done, for tokens that only their
  issuer can check or that it takes back.
- **Sign-in in a browser:** done, at an OpenID Connect provider, with sessions
  on the server, cookies (`HttpOnly`, `Secure`, `SameSite`) and a check of the
  origin of requests that change something. Sessions are in memory, in
  PostgreSQL for several instances, or in a store of the application. Several
  providers, the sign-out at the provider, and sessions that it ends: done. So are access tokens
  to call other services for a user, renewed with refresh tokens.
- **Passwords**, and rate limits on sign-in: left to the provider, which has to
  do both anyway. Not planned here.

### Phase 12: deployment and the rest

- **HTTPS and a container image:** done (`deploy/`): the server in an
  image `FROM scratch` (449 kB, run as `nobody`, read-only), behind Caddy
  for TLS, health-checked on `/ready`; published on 127.0.0.1 unless you
  choose otherwise.
- **HTTPS:** Rattle has no TLS, so the documented setup puts a reverse
  proxy (Caddy or nginx) in front, which terminates TLS and forwards to
  the server on loopback. Writing TLS in Rattle is out of scope.
- **Microservices:** what a service needs to work with others: an HTTP
  client with time limits, retries and a circuit breaker, and request IDs
  passed on from call to call (done, `framework/ironwire-client`), health and
  readiness for an orchestrator, and settings from the environment (done,
  `framework/ironwire-web`), events that are neither lost nor applied twice
  (done, `framework/ironwire-messaging`), and traces across services with
  metrics of requests (done, `framework/ironwire-telemetry`). Metrics of
  the database, of calls, events and jobs, and a warning about what may leak
  (done, `ironwire-telemetry` and `ironwire-heap`).
- **Static files:** done (`crates/paths`, `static_dir`): paths proven to
  hold no `.` or `..` segment, no hidden file, plain bytes only.
- **CORS:** done (`cors_origin`): one allowed origin or `*`, preflight
  answered.
- **In the framework** (Rust): request validation in handlers, database
  migrations (phase 10) and a sample application that uses every part.
- **Observability:** metrics (requests, latency, errors) on an internal
  route. Done (`metrics = on`, `GET /metrics`, Prometheus text format):
  answers by status class, refused requests, connections. Latency is not
  counted yet.
- **Next, on the Rattle side:** harden what exists (fuzzing, HTTP/1.1
  conformance tests) rather than add features.

### What we will not claim

Even with every phase done, the framework is proven where `docs/trust.md`
says, not everywhere: the compilers, the kernel, the reverse proxy, the
database, the Rust part with its dependencies, and the unproven glue are
trusted. Production use needs Rattle to be stable and supported, and the
security-sensitive parts (phase 11 in particular) to be audited.

## Modules of Spring Boot

What each official starter of Spring Boot has here, so that who comes from there
knows what to expect. From the
[list of Spring Boot 4.2.0](https://docs.spring.io/spring-boot/reference/using/build-systems.html),
read on 2026-12-22: 174 starters. A name stands without `spring-boot-starter-`.
80 of them (`-test`, `test-classic`) are for tests, and not in the table; here,
`ironwire-test` and the feature `testing` of a crate do that.

**Done** means: an optional crate or feature, tested against the real service,
also while that goes away, and merged. It never means that it does all that Spring's
does; `framework/README.md` says what it does not do. None of it is proven.

| Starters | Here | State |
|---|---|---|
| `spring-boot-starter`, `classic`, `logging`, `json`, `jackson` | `ironwire-web`: settings, logs, JSON with `serde_json`; `ironwire-config`: files of settings with profiles | done |
| `webmvc`, `web`, `webflux`, `tomcat`, `tomcat-runtime`, `jetty`, `jetty-runtime`, `reactor-netty` | `ironwire-web`, a server on the proven core | done |
| `validation` | `ironwire-web`: `validate` | done |
| `restclient`, `webclient` | `ironwire-client`, with retries and a circuit breaker | done |
| `security`, `security-oauth2-client`, `security-oauth2-resource-server`, `oauth2-client`, `oauth2-resource-server` | `ironwire-security` (PR 77 to 92) | done; passwords are left to the provider |
| `session-jdbc` | `ironwire-security`, feature `postgres` (PR 81) | done |
| `jdbc`, `data-jdbc`, `data-jpa`, `r2dbc`, `data-r2dbc` | `ironwire-data`: PostgreSQL with SQLx and SeaORM | done for PostgreSQL and SQLite |
| `flyway`, `liquibase` | `ironwire-data`: `Database::migrate` | done |
| `opentelemetry` | `ironwire-telemetry`: traces, metrics and the log | done |
| `mongodb`, `data-mongodb`, `data-mongodb-reactive` | `ironwire-mongo` | done |
| `restdocs` | `ironwire-openapi`: documents from the routes and types, and a page to read them | done |
| `quartz` | `ironwire-jobs`: jobs at set times, each on one instance at a time | done, not those that are made at run time |
| `cache` | `ironwire-cache`: in memory, with limits, each value loaded once; `SharedCache` of `ironwire-redis`, for all instances | done |
| `actuator`, `micrometer-metrics` | `ironwire-manage`: health in detail, settings and metrics on a port of their own | done, to read only: it changes nothing |
| `data-redis`, `data-redis-reactive`, `session-data-redis` | `ironwire-redis`: a connection that comes back, `SharedCache`; `RedisStore` of `ironwire-security` for sessions | done, without a cluster, Sentinel, and publish and subscribe |
| `mail` | `ironwire-mail`: over SMTP, encrypted | done, without DKIM and OAuth2 |
| `websocket` | `ironwire-websocket` | done, without compression and STOMP |
| none: `SseEmitter` of Spring MVC | `ironwire-sse`: server-sent events that a client which comes back does not miss, in memory or through Redis | done |
| none: `@TenantId` of Hibernate | `ironwire-tenants`: row-level security in PostgreSQL, and the customer in the keys of the other modules | done |
| `kafka`, `rabbitmq`, `amqp`, `amqp-rabbitmq` | `ironwire-messaging`, with NATS JetStream, RabbitMQ or Kafka | done |
| `batch`, `batch-jdbc` | `ironwire-batch`: long work in parts that goes on where it stopped, with PostgreSQL | done, without steps at the same time |
| `graphql` | `ironwire-graphql`: with limits on depth, cost, length and time | done, without subscriptions |
| `thymeleaf`, `freemarker`, `mustache`, `groovy-templates` | `ironwire-html`: templates that are checked when they are compiled; `Form` of `ironwire-web` | done |
| `elasticsearch`, `data-elasticsearch` | `ironwire-search`: with OpenSearch or Elasticsearch | done for documents and searches; without aggregations and changes of an index |
| `ldap`, `data-ldap` | `ironwire-ldap`: sign-in with the users and groups of a directory | done for sign-in, tested with OpenLDAP; it changes nothing in the directory |
| none: `server.ssl` of Spring Boot | HTTPS in `ironwire-web`, as an option | done for one certificate, with HTTP/2 as an option and HTTP/3 as an experiment; without ACME |
| `grpc-client`, `grpc-server` | `ironwire-grpc`: the four kinds of calls, deadlines, health, sign-in | done, without reflection and gRPC-Web |
| `security-oauth2-authorization-server`, `oauth2-authorization-server` | | not here: use Keycloak or another one that is reviewed; `scripts/test-keycloak.sh` tests with it |
| `security-saml2` | | not here: signed XML is hard to get right, and Keycloak turns SAML into OpenID Connect |
| `zipkin` | | not needed: OpenTelemetry's collector passes traces on to Zipkin |
| `data-rest`, `hateoas` | | not useful: tables as an API without a handler skip the rules of the application |
| `aspectj` | | not useful in Rust: middleware and functions do this |
| `gson`, `jsonb`, `kotlinx-serialization-json` | | not useful: other JSON libraries of Java and Kotlin |
| `log4j2`, `logback` | | not useful: logging libraries of Java; here, `tracing` |
| `jersey`, `jooq` | | not useful: another way to write what `ironwire-web` and SQLx do |
| `webservices`, `web-services` | | not planned: SOAP |
| `activemq`, `artemis`, `jms` | | not planned: JMS is an interface of Java |
| `integration`, `pulsar`, `rsocket`, `hazelcast` | | not planned: nobody has asked, and NATS or Redis covers most of it |
| `cassandra`, `data-cassandra`, `data-cassandra-reactive`, `couchbase`, `data-couchbase`, `data-couchbase-reactive`, `neo4j`, `data-neo4j` | | not planned: use the crate of the database next to `ironwire-web` |
| `batch-data-mongodb` | | not planned: `batch` will keep its state in PostgreSQL |
| `cloudfoundry`, `sendgrid` | | not planned: one hosting platform, and one mail service, which also takes SMTP |

**HTTPS in the framework** is a feature of `ironwire-web` with
[rustls](https://github.com/rustls/rustls), off unless it is asked for. It is tested and not
proven. Caddy stays the default, in `deploy/` and in the docs, and is what gets certificates by
itself: this feature does not. TLS written in Rattle stays out of scope.
**HTTP/2** is one more option there, with the crate `h2`, tested and not proven, and **HTTP/3**
an experimental one, with `quinn` and `h3`. The decision
of the [study](docs/study-http2.md) was not to write it in Rattle; since 2026-12-28 it is
[proven step by step](#http2-proven-step-by-step), and nothing of that is in use yet.

## Backlog

Planned on 2026-12-22, in this order. The first is in progress, the other
three have not started. The ideas came from a comparison with [segments.rs](https://segments.rs), a registry of Rattle
packages with an HTTPS server written in Rattle. Only ideas are taken: its
code is under the PolyForm Small Business licence, so none of it may be
copied into this repository.

1. **A server program with a proof of its own** (done for one connection). `server/` is built with
   `proved = False`. Try a separate program that serves one connection on
   file descriptors 0 and 1 (a systemd socket with `Accept=yes`) and exits:
   no `accept`, no threads. It would use the raw calls of `std::os::linux`,
   which have `io` contracts, and not `std::net`, which is unconfined.
   - Steps: read, write and a fixed answer; then `parse_request`,
     `lifecycle` and `dispatch_indexed`; then time limits.
   - Gate: `bazel build` checks, with no admit and no added axiom, that the
     program never panics and makes only the system calls on a fixed list;
     its speed is published next to the threads mode, with keep-alive and
     with one connection per request.
   - Stop if the first step cannot be proven, and write down why.
     `server/` stays as it is either way.
   - Result: [`oneconn/`](oneconn/README.md). Reads and writes with a fixed
     answer (PR 85); then `parse_request`, `lifecycle` and `dispatch`
     (PR 86); then answers with a body that changes, written with no heap by
     `response`'s fixed-buffer writers, proven to give the same bytes as the
     `Vec` ones. Every step is checked by `bazel build` with no admit and no
     added axiom. Speed: as fast as the threads mode with keep-alive, much
     slower with one connection per request (one process each); see
     `docs/benchmarks.md`.
   - Learned: Rattle's limit can name the descriptor of a write but not of a
     read, so "reads only of descriptor 0" rests on an IO clause, checked of
     the code only; `std::io::read` has no limit, so `oneconn` calls
     `std::os::linux::read`; each called crate needs a `specs/Allows.antt`
     saying its functions do no IO; and Rattle's list library had no lemma
     about `set` and `take`, so the writers into a buffer came with their own.
   - Time limits (done after): before each read it waits with `poll` on
     descriptor 0, 10 s for a request's first byte and what is left of 30 s
     until its last, then answers `408` or closes. The allowed calls grew
     by `poll` of one entry for descriptor 0 and `clock_gettime` of the
     monotonic clock, each pinned in the IO clause; checked by `bazel build`
     with no admit and no added axiom; a `poll` of descriptor 2 was
     rejected. Speed with keep-alive did not move (see
     `docs/benchmarks.md`).
   - Left: a limit that names the descriptor of a read or a `poll`
     (asked of Rattle in anthropics/rattle#1703), and the time to send
     answers to a client that reads slowly, still bounded by systemd.
2. **A guarantee card for each crate** (done): what is proven, the axioms, the
   system calls and the toolchain, on one short page.
   - Gate: the cards are generated from the build's verdicts, not written by
     hand, and a script fails when one is out of date.
   - Result: [`docs/cards/`](docs/cards/README.md), written by
     `scripts/cards.py` for the 13 crates and `oneconn`. From the build it
     takes the verdicts made, the axioms they list (`*.verdict.axioms`; none
     today) and the compiler's fingerprint; from the sources, each contract
     word for word, the marks, the `Allows.antt` table and any `admit` or
     `postulate` (none). `--check` fails, with a diff, when a card is out of
     date; a changed contract was caught that way.
   - Limits: a crate has no verdict of its own, so its card goes by its test
     programs' verdicts, which hold the whole crate; and the script reads
     the last successful build's outputs, so run it after a build that
     passed. Every module now states its `Allows.antt`: only `router`'s
     `compile` and the `push_` writers of `response` and `accesslog`, and
     `ironwire`'s `Response`, may allocate; nothing makes a system call
     but `oneconn`'s `main`.
3. **A prebuilt toolchain for contributors** (done), instead of hours of
   bootstrap. The one of segments.rs says it is built from the commit that
   we pin (`3237c14`); it also ships recorded proof results that are not
   checked again by default.
   - Steps: compare the hash of its compiler with that of our own bootstrap;
     read its licence; build `//crates/...` with it, with its recorded
     results turned off (`--define checked=off`).
   - Gate: the hashes are equal and every proof passes. Only then is it an
     option in `docs/setup.md`, next to the bootstrap.
   - Result: met. Bundle `2026.12.17`: compiler SHA-256 `f33002fb…`, equal
     to our bootstrap's; source tree equal to `3237c14`; its licence is
     Apache-2.0 for Rattle (its own tools are PolyForm and not used). With
     `--define checked=off`, a fresh cache and no network for build steps,
     `//crates/...` and `//oneconn` built in 7 minutes, 13 of 13 tests
     passed, and `oneconn.verdict` was byte-identical to ours. Now an
     option in [docs/setup.md](docs/setup.md), with the hash to check.
4. **HTTP/2, a study first** (studied: not now). Frames, HPACK and streams are a large piece of
   work, and a reverse proxy can already speak HTTP/2 to browsers.
   - Gate: a written spec and an estimate, then a decision to build or drop.
   - Result: [docs/study-http2.md](docs/study-http2.md). What would be
     worth proving (frame header, HPACK with Huffman and the dynamic table,
     the field rules, a stream machine that bounds resets and CONTINUATION
     frames, flow control) and how it would fit the crates; about 9 to 12
     crates' worth of work, as much as phases 1 to 9. Decision: not now,
     since the proxy already gives browsers HTTP/2 and the local hop gains
     next to nothing. Reopen for gRPC, a deployment with no proxy, or a
     measured bottleneck on the hop. For a deployment with no proxy, the
     Rust framework has it since 2026-12-23 as an option, not proven.

### HTTP/2, proven step by step

Decided on 2026-12-28 by the owner, against the "not now" of number 4 above. The parts are those of
the [study](docs/study-http2.md#what-would-be-worth-proving), smallest first. Until one of them is used, no
request over HTTP/2 meets proven code that it did not meet before.

1. **The head of a frame** (`crates/h2frame`, [spec](docs/spec-h2frame.md)): length, type, flags and
   stream, and the frames that a server refuses by their head alone. (Done.)
   - Gate: `bazel build` checks it with no admitted proof and no added axiom.
2. **HPACK integers and strings** (`crates/hpack`, [spec](docs/spec-hpack.md); RFC 7541, section 5): no
   overflow, no length over the limit, and what the RFC's encoder writes is read back. (Done.)
3. **The Huffman code** of those strings (`crates/huffman`, [spec](docs/spec-huffman.md); RFC 7541,
   section 5.2 and appendix B): bad padding refused, and a bound on what is decoded. (Done.)
4. **The HPACK decoder** with its tables, in three parts:
   - The start of a field line (`parse_line` in `crates/hpack`; RFC 7541, section 6) and the static table
     (`crates/hpacktable`, [spec](docs/spec-hpacktable.md); appendix A). (Done.)
   - The dynamic table, never larger than its limit (`add`, `resize` and `lookup` in the same crate;
     sections 2.3.2 and 4). (Done.)
   - A whole block of fields, with a bound on what it decodes to (`crates/hpackblock`,
     [spec](docs/spec-hpackblock.md); sections 3, 4.2 and 6), and a proof that each refusal is right. (Done.)
5. **Streams**, in three parts:
   - The states of one stream (`crates/h2stream`, [spec](docs/spec-h2stream.md); RFC 9113, section 5.1). (Done.)
   - The streams of a connection (`crates/h2conn`, [spec](docs/spec-h2conn.md); sections 5.1.1, 5.1.2, 6.10
     and 10.5): their numbers, and limits on how many are open, on resets and on CONTINUATION. (Done.)
   - Flow control (`crates/h2flow`, [spec](docs/spec-h2flow.md); sections 5.2 and 6.9). (Done.)
6. **The fields of a request**, in two parts:
   - Names, values, pseudo-header fields, and fields that have no place in HTTP/2 (`crates/h2field`,
     [spec](docs/spec-h2field.md); RFC 9113, sections 8.1 to 8.3). (Done.)
   - `host` against `:authority`, and `content-length` against the DATA frames (`crates/h2message`,
     [spec](docs/spec-h2message.md); sections 8.1.1 and 8.3.1). (Done.)

**To use step 1**, export it in `ffi/`, and let `ironwire-web` count frames with it (`Frames` in
`src/http2.rs`), which today reads heads by itself to stop floods; `h2` goes on reading them after it. A
change of `ffi/` needs a release before CI is green again, since its other jobs use the core of the last one, so
this goes with the next release.
Gate: the tests of floods and h2spec pass as before, and the cost for each request is published.

**Whether `h2` can be replaced**: studied on 2027-01-02, with measurements, in
[docs/study-h2-crate.md](docs/study-h2-crate.md). It should not be. The proven crates go in front of it instead, and check that
what it decodes is what the client sent. Next, in this order:

1. Step 1 in `ironwire-web`, as above, with the next release.
2. The payload of HEADERS and DATA, without its padding and priority, proven (`content` in `crates/h2frame`,
   [spec](docs/spec-h2frame.md#what-is-in-a-payload-content); RFC 9113, sections 6.1 and 6.2). (Done.)
3. The fields of each request, read by the proven crates and compared with those that `h2` gives.
4. `h2conn` in place of the counters of `ironwire-web`.

### Toward a framework that others can use

Planned on 2026-12-23. Even once Rattle is stable, its
proofs cover only the proven core; what a team needs to use the framework
is around it.

1. **Install without Bazel or Rattle.** Today a Rust user has to build
   `libironwire_core.so` with Bazel and Rattle, which takes hours and much
   disk.
   - Steps: attach the built library to each release, with its SHA-256;
     let `framework/ironwire-core/build.rs` fetch it and check the hash
     when `IRONWIRE_CORE_LIB_DIR` is not set; publish the crates on
     crates.io (they are `publish = false`); then other targets than
     Linux x86-64, as far as Rattle supports them.
   - Gate: a new project with only `ironwire-web` in its `Cargo.toml`
     builds and serves, on a machine with no Bazel.
   - Step 1 done: `ironwire-core-0.13.0-x86_64-linux.tar.gz` is attached
     to v0.13.0 (the library and the native answers that the tests compare
     with), and `scripts/fetch-core.sh` fetches it, checks its SHA-256 and
     puts it in `framework/core-lib/`. In a container with no Bazel, after
     that one command, 64 of 64 tests of `ironwire-core` and `ironwire-web`
     passed.
   - Step 2 done: `ironwire-core`, `ironwire-web` and `ironwire-test`
     0.14.0 are on crates.io, and the package of `ironwire-core` brings the
     prebuilt core ([docs/publishing.md](docs/publishing.md)). In a clean
     Linux container with no Bazel, a new project with only these crates
     and Tokio built, and `cargo run` served a route (200) and a 404. After
     0.15.0, a program has the core inside and is
     [one file to copy](framework/README.md#one-file-to-copy). Left: other platforms, as far as Rattle builds for
     them (today Linux x86-64 only).
2. **A stable API.** Semantic versions, a list of changes with each
   release, and a guide to move from one version to the next.
   - Gate: a release that changes a public item says so, and the guide
     shows the change.
   - Done: [`CHANGELOG.md`](CHANGELOG.md), [what a version
     promises](docs/stability.md), [the guide](docs/upgrading.md), and
     the public items of all crates in `framework/api/`, which CI compares
     with the code. That a change has its line in the list is for the
     review to see. Next: a new major version of PostgreSQL in the
     template, with the migration of the data.
3. **Documentation for users.** API docs (docs.rs once the crates are
   published), one tutorial from an empty folder to a deployed
   application, and a template so that one command starts a project.
   - Gate: someone who has not seen the project follows the tutorial to
     the end with no help.
   - Done: [docs/getting-started.md](docs/getting-started.md) goes from an
     empty folder to a server with HTTPS, and `scripts/test-guide.sh` runs
     its commands, but for those that need a server; the API docs have no
     warning, and each crate but `ironwire-core` has an example. One command
     starts a project, `scripts/new-app.sh`, from a clone. Left: that
     somebody else follows it; and a template for `cargo generate`, which
     needs `ironwire-data` on crates.io, since a template without a clone
     has nothing else to take it from.
4. **Security over time.** `SECURITY.md` (how to report a flaw, and what
   happens then), automatic updates of dependencies, and `cargo audit` in
   CI. An outside review of sign-in, the most exposed part, is for the
   owner to arrange; the reviews so far were by Claude.
   - Gate: CI fails on a dependency with a known advisory. Done, with
     `cargo deny` in `framework.yml`: seen to fail without each of its two
     exceptions, and with one that is not needed. Left: the outside review.
5. **Real applications.** One or two applications that run for weeks,
   watched for memory growth, restarts and slow answers, to find what the
   tests do not.
   - Gate: a written report of what ran, for how long, and what broke.

**What comes next**, planned on 2026-12-24, in this order, one pull request or two for each. All of it
will be tested and not proven. From number 3 on, a module comes with its recipe and its line in
[`llms.txt`](llms.txt), as [CONTRIBUTING.md](CONTRIBUTING.md) says.

1. **A kit for language models** that write applications with Ironwire (done): [`llms.txt`](llms.txt), an
   `AGENTS.md` in each new application, [a small tested application for each
   task](framework/examples/recipes/README.md), and compiler errors that say what to do.
   - Gate: a model with only the published documents writes a small service, with sign-in, database, events
     and tests, without help. [What was tried, and what that does not show](docs/llm-trial.md).
2. **To see what an application does, and memory that grows** (done). Metrics of SQL, calls, events, jobs, caches,
   connections and refusals, with labels that are bounded; traces of SQL without its values; the log over
   OTLP too; memory, descriptors, threads and tasks of the process. A watcher that says, in one clear
   warning, that something may be growing without end, and what; profiles of the heap, if asked for. Then a
   kit with Grafana that starts with one command, with dashboards and alerts.
   - Gate: programs that leak on purpose (a map, tasks, sockets, a channel that nobody reads) are each found
     and named, and healthy ones raise no warning. CI checks that the dashboards name metrics that exist.
     [How to use it](docs/memory.md), and [the kit](framework/README.md#to-look-at-it).
3. **Limits for each client, and protection against doubles** (done). A rate limit by
   user, key or address, in memory or in Redis (429 with `Retry-After`); and
   `Idempotency-Key`, whose answer is kept in PostgreSQL in the transaction of
   the handler.
   - Gate: a request that is sent again counts once, with the process killed
     at every moment.
4. **gRPC** (done), server and client, on the HTTP/2 of `ironwire-web`, with its limits
   and its sign-in.
   - Gate: the four kinds of calls, deadlines and cancelling, with a client and
     a server that are not ours.
5. **Sagas** (done). Work of several steps in several services, with an undo for each,
   on the outbox and inbox of `ironwire-messaging`.
   - Gate: after a kill at any moment, each step and each undo counts once; an
     undo that goes on failing is put aside for a person, loudly.
6. **Files** (done). Forms with files, read as a stream with limits, and storage on disk
   or in S3, with signed links that expire.
   - Gate: tested against a real server that speaks S3.
7. **MCP** (done), so that an AI assistant can use chosen routes as tools, with the
   rights of the user who signed in, limits, and a log of each call.
   - Gate: tested with a client that is not ours. The framework cannot take away
     the risk of prompt injection, and the documents say so.
8. **A list of all applications** (done, [`ironwire-board`](framework/README.md#all-applications-on-one-page)), with their health, versions and links to Grafana: a program of its own,
   which only reads what `ironwire-manage` shows, and only from addresses on its list.
   - Gate: it cannot be made to ask another address, and what an application says stays text.
9. **Server-sent events** (done, [`ironwire-sse`](framework/README.md#server-sent-events)), over HTTP/1.1, 2 and 3: a client that comes back goes on where it was, one that
   reads too slowly holds up nobody, and several instances share them.
   - Gate: a browser that loses its connection misses nothing that is still kept.
10. **An audit log** (done, before number 7, which writes into it). Who changed what and when, in the transaction of the change, in a table to which the
    application can only add, with a chain of hashes.
    - Gate: a line that was changed or taken away by the application's own user is refused, or found.
11. **Several customers in one application** (done, [`ironwire-tenants`](framework/README.md#several-customers-in-one-application)). The customer comes from who is signed in, never from a header
    that anyone can send. Row-level security in PostgreSQL, and the customer in the keys of all else: cache,
    Redis, jobs, events, files, search, limits.
    - Gate: tests that try to read the data of another customer, through each module.

Also planned on 2026-12-23, and listed here so that each has one owner:
a proven loop that accepts and serves many connections, from `oneconn` (done: [`manyconn/`](manyconn/README.md), proven never to panic, to make no system call outside a fixed list, and to read, write and close only descriptors that its `accept4` gave; next, that a slot keeps the connection it was given, and writes that do not block the loop);
a proven tree of routes (done, two levels: the index keeps the key of each pattern's first segment and how many routes in a row share it, and `dispatch_indexed` jumps over the whole group when the path's first segment cannot be that literal; proven; about 5% faster on the 25-route benchmark table, about 37% on a table of 110 routes, 56 ns against 89 ns); CI that checks the proofs on each PR; HTTP/2 and
HTTP/3 as options of `ironwire-web`, tested and not proven (done); WebSocket in a
real browser, Kafka with several brokers, and the cost of new HTTPS
connections (done: [framework/README.md](framework/README.md) and
[docs/benchmarks.md](docs/benchmarks.md)); fuzzing of the Rust parsers
(done: [framework/README.md](framework/README.md#fuzzing), one hour for each of eight targets).

Not planned: TLS, QUIC and cryptography in Rattle. They need an outside
security review, and the reverse proxy already terminates HTTPS.

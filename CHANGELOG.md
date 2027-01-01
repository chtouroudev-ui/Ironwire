# Changes

What changes for somebody who uses Ironwire, the newest first. What a version promises is in
[docs/stability.md](docs/stability.md), and what to do for a new one in
[docs/upgrading.md](docs/upgrading.md). Releases up to 0.13.0 are described on the
[page of releases](https://github.com/chtouroudev-ui/Ironwire/releases).

## Not released yet

The proven core has changed: until the next release, the tests of `framework/` on `main` need the core of
`scripts/build-core.sh`, since the one of `scripts/fetch-core.sh` still refuses HTTP/1.2.

### Added

- `framework/examples/expenses`: a whole application, for friends who share expenses, and a list of what the framework did not have for it.

### Changed

- `ironwire-core`: the proven core is inside the program, unchanged, so an application is
  [one file to copy](framework/README.md#one-file-to-copy). `LD_LIBRARY_PATH` and an rpath do nothing for it any more. It needs
  `memfd_create` and `/proc`; `IRONWIRE_CORE_LINK=dynamic` at build time links to the library as before.
  [What you can remove](docs/upgrading.md#from-015-to-the-next-version).

### Fixed

- The request-line parser reads HTTP/1.2 through HTTP/1.9 as HTTP/1.1 (#122).

## 0.15.0, 2026-12-28

The proven crates and the library that `framework/` calls have not changed since 0.14.0. What is new is Rust around them, tested and not
proven, and nobody from outside has reviewed it: 11 more crates, for limits, requests that count once, files, sagas, gRPC, an audit log,
several customers in one application, tools for AI assistants and server-sent events among them; metrics that warn of leaks, with
dashboards; and documents for people and for language models that write applications. As before, only `ironwire-core`, `ironwire-web` and
`ironwire-test` go to crates.io. [What to change in your program](docs/upgrading.md#from-014-to-015).

### Added

- For language models that write applications: [`llms.txt`](llms.txt), an `AGENTS.md` in each new application, and
  [a small tested application for each task](framework/examples/recipes/README.md).
- `ironwire-web`: the compiler says more about what is wrong with a handler, its arguments and its result, and
  the server at its start which address it cannot have.
- `FromRequest::TAKES_BODY`. An argument of your own that takes the body should set it.
- `?` turns an `AppError`, `DataError`, `MongoError` and so on into a `BoxError`, so that `main` can use it.
- The template for an application can put HTTPS in front of it (`docker compose --profile https`), and
  `docs/getting-started.md` goes on to a server.
- `ironwire-telemetry`: metrics of connections, SQL and its pool, calls, events, jobs, caches, the process and Tokio; statements
  as spans, without their values; the log over OTLP with `OTEL_LOGS_EXPORTER=otlp`; and a warning if memory, tasks,
  files, connections or a queue keeps growing. `watch` adds something of the application.
- `scripts/observability.sh start`: Grafana with dashboards and alerts for all that, on one machine. Its stores
  answer only who has the certificate that the first start makes.
- `ironwire-heap`: which function holds the memory of a program, at `/heap` of `ironwire-manage`.
- `ironwire-cache`: `named`, the name of a cache in the metrics.
- `ironwire-limits`: so many requests for each address, user or key, counted by one instance or by all in Redis.
- `ironwire-idempotency`: requests with an `Idempotency-Key` count once, and a repeat gets the same answer.
- `ironwire-audit`: who changed what and when, in the transaction of the change, in a log to which the application can only add, and
  whose chain of hashes shows a change. (Its tables are not those of the commits before 28 December 2026: who tried one of those
  deletes them, and migrates again.)
- `ironwire-mcp`: handlers as tools for AI assistants, over the Model Context Protocol (2026-07-28, 2025-11-25 and 2025-06-18), with
  the rights of the user who signed in, limits and a log of each call.
- `ironwire-board`: a program whose page shows the health and the version of all applications, with links to Grafana.
- `ironwire-client`: `never_proxy`, for calls that no `HTTP_PROXY` may see.
- `ironwire-sse`: server-sent events. A page that has lost its connection goes on where it was, at any instance if the events go through
  Redis, and one that was away for too long hears that it has missed some.
- `ironwire-tenants`: several customers in one application. The customer comes from who is signed in; PostgreSQL leaves out the rows of
  others by itself (row-level security), and the application does not start if a table is open to all. Keys for caches, Redis, files, limits
  and feeds, one search index for all, and events that say whose they are.
- `ironwire-data`: `TestDatabase::connect_bound`, a user who is bound by row-level security.
- `ironwire-redis`: `Redis::connect_to_block`, a connection for commands that block.
- `ironwire-web`: over HTTP/1.1, what the stream of an answer gave before it failed is still sent, as it was over HTTP/2 and HTTP/3.
- `ironwire-files`: forms with files, read while they arrive and checked by their content, on a disk or in S3, with links that end.
- `ironwire-saga`: work of several steps in several services, with an undo for each step, that goes on after a kill.
- `ironwire-grpc`: gRPC services on the HTTP/2 of `ironwire-web`, with limits, deadlines, sign-in and health; and calls to others.
- `ironwire-security`: `AuthUser::expires`; `ironwire-websocket`: `until`, so that a conversation ends with a sign-in.
- `ironwire-web`: `Methods::streamed`, for handlers that read a body while it arrives, over all versions of HTTP, and trailers in answers over HTTP/2 and HTTP/3.
- `scripts/fuzz-framework.sh` fuzzes what reads bytes from outside, with nine targets.
- The public items of each crate, in `framework/api/`, and the rules for versions (`docs/stability.md`).

### Changed

- `ironwire-web`: if the server itself stood still, for example for a slow disk, an upload gets its `UPLOAD_GRACE_SECONDS` again and
  not a 408.
- `ironwire-web`: the sizes of chunks and trailers are not read again for each byte that arrives after them.
- `ironwire-data`: a text with U+0000, which PostgreSQL cannot store, is a 422 and not a 500, and `DataError::is_invalid_text` says so.
- `ironwire-web`: over HTTP/3, a body for which `MAX_BODIES_BYTES` has no room ends only its request, and not the connection.
- `/ready`, the health of `ironwire-manage` and that of `ironwire-grpc` check once a second at most, also when those who
  ask do not wait. All who ask within a second get the same answer.
- `ironwire-test`: a `Host` that a test sends takes the place of `Host: test`, and is no second one.
- `ironwire-security`: with `OIDC_LOGOUT_URL`, `POST /logout` answers 200 with a small page that goes on to the provider, and no 303, so
  that a form on a page with `form-action 'self'`, such as those of `ironwire-html`, can sign a user out there.
- `ironwire-web`: a handler with two arguments that take the body does not compile. Before, the second one always
  found it empty.
- The template for an application uses PostgreSQL 17.12 instead of 17.6 (#139).
- Not shown in the documents any more, and no promise: `log_layer`, `upgrade::is_https` and
  `trace::{Tracer, set_tracer, adopt, inject}` of `ironwire-web`, and `testing` of `ironwire-messaging`. They
  are for the other crates here, and still compile.

### Fixed

- `ironwire-graphql`: its documents did not say that an application needs `async-graphql` as a dependency of its own.
- The container image of an application from the template builds again. It did not since 0.13.0:
  [what to change](docs/upgrading.md#from-012-to-013) in one that you have.
- `ironwire-web`: over HTTP/2, a client could lose the end of the last answer of a connection, which has 1,000 requests at most, if the
  answer was long and the client read it slowly. The server hung up without waiting for it.
- `ironwire-web`: whether a request line with a version such as `HTTP/2.0` got 505 or 400 could depend on how
  its bytes arrived.

## 0.14.0, 2026-12-23

### Added

- `ironwire-web`: HTTP/2 over HTTPS, with the feature `http2` (#124), with shares for each client address (#128).
- `ironwire-web`: HTTP/3 as an experiment, with the feature `http3` (#131, #135).
- `scripts/fetch-core.sh` fetches the prebuilt core, so that cargo needs no Bazel (#127).
- `manyconn/`: a proven server for many connections (#126, #129).
- `SECURITY.md`, and a daily look for known weaknesses in the crates that the framework uses (#136).

### Changed

- The proven router skips routes, and groups of them, by their first segment. It gives the same answers, faster (#130, #134).

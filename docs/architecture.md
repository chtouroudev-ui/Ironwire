# Architecture

This document describes how the repository is organised and why. It
describes the intended layout; most directories are still empty.

## Principles

- **Proven code and unproven code never mix.** Proven Rattle crates live in
  `crates/`. Comparison implementations (Rust, later maybe Go or Java) live in
  `bench/`. Nothing in `crates/` depends on `bench/`.
- **One crate per building block.** Each crate has the same layout: code,
  specification, proofs, tests.
- **Specifications are the contract.** A crate's guarantees are exactly what
  its `specs/` say, no more. They are kept short and readable.
- **No foreign code in proven crates.** Rattle's no-undefined-behaviour
  guarantee only holds without FFI, so proven crates do not use it.
- **In-memory first.** Every crate works on byte buffers. Network I/O lives
  in `server/`, a separate, clearly marked unproven layer that only calls
  the crates.
- **Foreign code stays outside `crates/`.** `ffi/` exports proven code
  through a C interface, and `framework/` calls it from Rust. They depend on
  the crates, never the other way round, and neither is proven.

## Layout

```
ironwire/
├── README.md
├── ROADMAP.md
├── CONTRIBUTING.md
├── LICENSE                  # Apache-2.0
├── NOTICE                   # Rattle attribution (Anthropic)
├── MODULE.bazel             # depends on @rattle (tested commit noted inside)
├── .bazelversion            # Bazel 9.3.1, same as Rattle
├── .bazelrc                 # imports user.bazelrc
├── user.bazelrc.example     # where your Rattle checkout is
├── crates/                  # PROVEN: each crate has src/, specs/, proofs/
│   ├── request_line/        # milestone 1: the request line
│   ├── headers/             # milestone 2: header fields
│   ├── request/             # milestone 2: the whole request, head and body
│   ├── body/                # milestone 3: framing and chunked bodies
│   ├── router/              # milestone 4: routes, parameters, queries
│   ├── response/            # phase 7: status line, fields, lengths
│   ├── connection/          # phase 7: keep-alive or close
│   ├── ironwire/            # phase 7: the handler API (thin glue)
│   ├── json/                # phase 8: JSON validation
│   ├── lifecycle/           # phase 9: what a connection does next
│   ├── config/              # phase 9: the settings file
│   ├── accesslog/           # phase 9: access log lines
│   ├── h2frame/             # HTTP/2: the head of a frame (no server uses it yet)
│   ├── hpack/               # HTTP/2: integers, strings and field lines of HPACK (no server uses it yet)
│   ├── huffman/             # HTTP/2: the Huffman code of HPACK (no server uses it yet)
│   ├── h2conn/              # HTTP/2: the streams of a connection (no server uses it yet)
│   ├── h2field/             # HTTP/2: the fields of a request (no server uses it yet)
│   ├── h2flow/              # HTTP/2: the windows of flow control (no server uses it yet)
│   ├── h2message/           # HTTP/2: the host and the length of a request (no server uses it yet)
│   ├── h2stream/            # HTTP/2: the states of a stream (no server uses it yet)
│   ├── hpackblock/          # HTTP/2: a whole block of HPACK fields (no server uses it yet)
│   ├── hpacktable/          # HTTP/2: the two tables of HPACK (no server uses it yet)
│   └── paths/               # phase 12: safe static file paths
│       ├── BUILD.bazel      # rattle_library + tests
│       ├── src/lib.rt       # the code
│       ├── src/tests.rt     # the tests
│       ├── specs/Lib.antt   # what the code must compute
│       └── proofs/          # loop invariants and theorems
├── corpus/                  # inputs shared by tests and benchmarks
├── server/                  # phase 5 on: experimental server, UNPROVEN I/O layer
├── deploy/                  # phase 12: container image, Caddy for HTTPS
├── ffi/                     # the crates as a shared library, UNPROVEN glue
├── framework/               # Rust that calls that library, UNPROVEN
│   ├── examples/            # sample applications, and the service of bench/crud
│   ├── ironwire-batch/      # long work in small parts, which goes on where it stopped
│   ├── ironwire-cache/      # values in memory, each loaded once
│   ├── ironwire-client/     # HTTP calls to other services: retries, circuit breaker
│   ├── ironwire-config/     # settings from files, with profiles
│   ├── ironwire-core/       # the safe wrapper, its tests and load test
│   ├── ironwire-data/       # PostgreSQL and SQLite: pool, repositories, transactions, migrations
│   ├── ironwire-grpc/       # gRPC services on the HTTP/2 of ironwire-web, and calls to others
│   ├── ironwire-graphql/    # GraphQL, with limits on what a query can cost
│   ├── ironwire-heap/       # which function holds the memory, with jemalloc
│   ├── ironwire-html/       # pages from templates
│   ├── ironwire-idempotency/ # requests that count once, with PostgreSQL
│   ├── ironwire-jobs/       # work at certain times, on one instance at a time
│   ├── ironwire-ldap/       # sign-in with the users of an LDAP directory
│   ├── ironwire-limits/     # so many requests for each client, in memory or in Redis
│   ├── ironwire-audit/      # who changed what, in a chain of hashes
│   ├── ironwire-files/      # files from clients: forms, a disk or S3, links that end
│   ├── ironwire-mcp/        # handlers as tools for AI assistants
│   ├── ironwire-mail/       # e-mail over SMTP
│   ├── ironwire-websocket/  # talks with a client that go on after HTTP
│   ├── ironwire-sse/        # pages that follow what happens, and miss nothing
│   ├── ironwire-manage/     # health, information, metrics, on an address of their own
│   ├── ironwire-board/      # a program: all applications on one page, from their ironwire-manage
│   ├── ironwire-saga/       # work of several steps in several services, with an undo for each
│   ├── ironwire-messaging/  # events between services: NATS JetStream, RabbitMQ or Kafka, outbox, inbox
│   ├── ironwire-mongo/      # MongoDB: repositories, filters, transactions
│   ├── ironwire-openapi/    # OpenAPI documents from routes and types
│   ├── ironwire-redis/      # Redis, and a cache that all instances share
│   ├── ironwire-search/     # full text search, with OpenSearch or Elasticsearch
│   ├── ironwire-security/   # sign-in: access tokens, OpenID Connect, roles, CORS
│   ├── ironwire-telemetry/  # traces, metrics and logs with OpenTelemetry, and what may leak
│   ├── ironwire-tenants/    # several customers in one application, each with its own data only
│   ├── ironwire-web/        # the web framework: server, router, arguments, errors
│   ├── ironwire-test/       # a client that tests an application without a network
│   └── starter/             # what scripts/new-app.sh copies for a new application
├── bench/
│   ├── rattle/              # Rattle measurement binary
│   ├── rust/                # httparse and matchit; load, fuzz and conformance clients
│   └── crud/                # CRUD services in other stacks, for comparison
├── docs/
│   ├── architecture.md      # this file
│   ├── setup.md             # install and build Rattle
│   ├── spec-*.md            # the specs explained in plain English
│   ├── trust.md             # what is proven, tested, assumed
│   ├── findings.md          # the research questions, answered so far
│   └── benchmarks.md        # method and raw results
└── scripts/                 # build, benchmark, load, fuzz and conformance scripts; see scripts/README.md
```

A crate is created only when its phase starts.

## Anatomy of a crate

A Rattle crate is a Bazel target declared with `rattle_library`. Building it
compiles the code **and** checks every proof; a crate whose proofs fail does
not build.

| Path | Role | Executed? |
|---|---|---|
| `src/lib.rt` | Rattle code, with `requires` / `ensures` contracts on public functions | Yes |
| `specs/*.antt` | Mathematical definitions in AnTT that contracts refer to | No |
| `proofs/Invariants.antt` | Loop invariants and termination measures | No |
| `proofs/Lib.antt` | Proof goals the default tactic does not close on its own | No |
| `tests/` | Ordinary tests over `corpus/` | Yes |

For syntax, always start from Rattle's official guide and the examples in the
Rattle repository. Do not guess syntax or APIs.

## Dependencies

- **Rattle** is an external Bazel module. Its rules need a local checkout
  with a built compiler, so `user.bazelrc` points Bazel at it with
  `--override_module`. `MODULE.bazel` records the Rattle commit that Ironwire
  is tested with. Upgrades are deliberate, in their own pull request.
- **Target platform**: x86-64 Linux only (AVX2, no glibc), as required by
  Rattle.

## Continuous integration

Building the Rattle compiler needs 32 GiB of RAM and several hours, which free
GitHub Actions runners do not offer. The options are to build the toolchain
once and cache it in a Docker image, or to run CI on a self-hosted runner.
There is no CI yet: proofs, tests, load, fuzzing and conformance checks are
run by hand on a build machine, with the scripts of `scripts/`.

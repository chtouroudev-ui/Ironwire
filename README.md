# Ironwire

[![proofs](https://github.com/chtouroudev-ui/Ironwire/actions/workflows/proofs.yml/badge.svg)](https://github.com/chtouroudev-ui/Ironwire/actions/workflows/proofs.yml)

An HTTP/1.1 core for backends whose parsers, router and response writers come
with machine-checked proofs, written in
[Rattle](https://github.com/anthropics/rattle).

> **Research project. Not for production.** Rattle is Anthropic's
> research-preview language: not maintained, not security audited, with known
> holes. Ironwire is an independent project, **not affiliated with or endorsed
> by Anthropic**.

## The problem

Parsers are where backends meet hostile bytes. If a proxy and the server behind
it disagree on where a request ends, an attacker can hide a second request in
the first (request smuggling). If a header value can hold a line break, a client
can write headers of its own.

Tests and fuzzing sample such inputs. Ironwire explores whether a proof can
cover all of them, at the speed of hand-tuned Rust.

## In three numbers

| | |
|---|---|
| **74 ns** per request head | against 158 ns for Rust's [httparse](https://github.com/seanmonstar/httparse) on the same 120 heads. The SIMD step that makes the difference is proven too. [Method and caveats](docs/benchmarks.md#2026-12-21-whole-request-heads) |
| **22 crates**, 0 axioms | every contract is checked by `bazel build`, with no admitted proof and no axiom added. [Guarantee cards](docs/cards/README.md) give each one word for word |
| **51 planted bugs**, all refused by the proofs | 4 of them got past the tests, the RFC cases and the fuzzer; the fuzzer on its own caught 13. The tests were written alongside the proofs, so read [how it was measured](docs/findings.md#2-do-the-proofs-catch-bugs-that-tests-and-fuzzing-miss) |

## What is proven

| Part | Proven | Only tested | Assumed |
|---|---|---|---|
| **Reading requests**: `request_line`, `headers`, `body`, `request` | never panics, stays inside the buffer, gives exactly the answer of its specification, and a decided head never changes when more bytes come; **a body length is accepted only with exactly one framing field** | 213 request lines and 120 heads with their prefixes, hand-written inputs | the specs match RFC 9112 and RFC 9110 |
| **Routing**: `router` | equal to its spec; the index gives the same answer as the plain table; bad escapes, NUL and a hidden `/` in a parameter are refused | 92 inputs | the spec says what a route should match |
| **Writing responses**: `response` | a header field that is written is read back as the same name and value, so **no header can be injected**; lengths read back as written | 51 inputs | the specs of `headers` and `body` |
| **The connection**: `connection`, `lifecycle` | when it stays open; an answer only for a complete request; a time limit always ends it | sequences of events | the server reports what really happened |
| **Smaller parts**: `json`, `config`, `accesslog`, `paths` | equal to their specs; no log injection; no `..` or hidden file in a safe path | hand-written inputs | the specs; no symbolic link leaves the folder of files |
| **HTTP/2, its first pieces**: `h2frame`, `hpack`, `huffman`, `hpacktable`, `hpackblock`, `h2stream`, `h2conn`, `h2flow`, `h2field`, `h2message` | the head of a frame read as RFC 9113 says; a frame with a length or a stream that a client may not send is refused by its head; the content of DATA and HEADERS is found between priority and padding; the integers and strings of compressed fields, with no overflow and no length over the limit; their Huffman code, where a text comes out if and only if the bytes are its code, and never more than there is room for; the static table, and a dynamic one that never exceeds its limit; and a whole block of fields, where those that come out are the ones that the block means, and never take more than the room given, and a block is refused only if it means nothing or too much for that room; and the states of a stream, where a closed one never opens again, takes nothing and sends nothing; and the counts of a connection, where whatever the client sends, open streams, resets by either side (Rapid Reset, MadeYouReset) and field blocks in many frames (CONTINUATION floods) stay within their limits, as long as the program reports each frame once and rightly; and flow control, where no more is sent in a window than the other side allowed; and the fields of a request, where an accepted one has each pseudo-header field at most once and before all others, no field about a connection (such as `transfer-encoding`), and no CR, LF or NUL in any; its `host` is its `:authority`, and its body is as long as its `content-length` says. **No server uses them yet** | hand-written inputs | the specs match RFC 9113 and RFC 7541 |
| **`oneconn/`**, a server for one connection | its own I/O too: never panics, and makes no system call but reads, waits and clock readings for its input and writes to its output | `strace`, a benchmark | Rattle's runtime, Linux, systemd |
| **`manyconn/`**, a server for many connections | never panics; makes no system call outside a fixed list (sockets, `epoll`, reads, writes, `close`, the clock); reads, writes and closes only descriptors that its `accept4` gave | the fuzzer, 22 RFC cases, a benchmark | Rattle's runtime, Linux |
| **`server/`**, **`ffi/`**, **`framework/`** and `crates/ironwire` | **nothing**: they call the proven crates | 56 million checked requests, 4 million mutated ones and 42 RFC cases on `server/`; [more for the framework](docs/trust.md#per-module-status) | everything they depend on |

Everywhere, the Rattle front end, its model of x86-64 Linux and the
specifications are assumed. **A proof only covers what its specification says**:
if the specification is wrong, the proven code is wrong too. Read it in
`crates/<module>/specs/` before you rely on a guarantee.

The full boundary, module by module, is in [docs/trust.md](docs/trust.md), with
the [known limitations of Rattle](docs/trust.md#known-rattle-limitations-and-what-ironwire-does-about-them).
The rules that no proof checks where Rust calls the core are in
[ffi/README.md](ffi/README.md#rules-kept-by-hand).

## Why HTTP/1.1

- **That is where the ambiguity is.** HTTP/1.1 marks the end of a request in
  text, in two ways that can contradict each other: `Content-Length` and
  `Transfer-Encoding`. HTTP/2 gives the length of every frame.
- **That is what reaches a backend.** Browsers can speak HTTP/2 or HTTP/3 to the
  reverse proxy, but [the one in `deploy/`](deploy/README.md), Caddy, speaks
  HTTP/1.1 to the server behind it by default.
- **The rest is a long way.** The [HTTP/2 study](docs/study-http2.md) estimates
  about as much work as all the proven crates together, for almost no gain behind
  a proxy. It has begun, in small steps, with [the head of a
  frame](docs/spec-h2frame.md) and the [integers and strings of
  HPACK](docs/spec-hpack.md), its [Huffman code](docs/spec-huffman.md), its
  [tables](docs/spec-hpacktable.md) and [whole blocks of fields](docs/spec-hpackblock.md), the
  [states of a stream](docs/spec-h2stream.md), the [streams of a connection](docs/spec-h2conn.md) with
  their limits, [flow control](docs/spec-h2flow.md), the [fields of a
  request](docs/spec-h2field.md), and [what it says twice](docs/spec-h2message.md), its host and its length. They are
  to check what the crate `h2` decodes, [not to replace it](docs/study-h2-crate.md). The Rust framework
  [has HTTP/2 as an option](framework/README.md#http2), unproven, with limits for each client address,
  [HTTP/3](framework/README.md#http3) as an experiment, and WebSocket, tried in three real browsers.

The proofs cover how Ironwire reads a request, not how the proxy does. Ironwire
does its half by refusing what could be read in two ways.

## Research questions

1. **Is the proven version as fast as Rust?** On whole heads it is about twice
   as fast as httparse. On chunked bodies it is 6% slower than a loop over
   httparse, and its router is about twice as slow as matchit on a table of
   25 routes. Its index jumps over groups of routes that share a first
   segment, which made a table of 110 routes 37% faster. The proofs leave
   no trace in the binary; these gaps come from the algorithms.
2. **Do the proofs catch bugs that tests and fuzzing miss?** Some. Of 51 bugs
   that the proofs refused, 4 were caught by nothing else. Two were real holes in
   the JSON validator, such as accepting `[1` with no closing bracket, and tests
   cover them now. One was a read past the end of a path that the server never
   triggers, and one changes no answer. The bugs are small edits that we chose
   ourselves, not a sample of real ones.
3. **Can a real backend be built on these parts?** The parsing core already runs
   in two servers under load without a wrong answer. Most of a backend around it
   is still unproven.

The evidence and its limits: [docs/findings.md](docs/findings.md),
[docs/soak.md](docs/soak.md) (two applications that have run for five days) and
[docs/benchmarks.md](docs/benchmarks.md), which also compares a small CRUD
service with Go, Node, Spring Boot and Python.

## Two ways to run it

- **[`oneconn/`](oneconn/README.md)** is the smallest and the most proven: one
  process per connection, no heap, its own I/O proven. It is as fast as
  `server/` with keep-alive, and 10 to 30 times slower with a connection per
  request.
- **[`manyconn/`](manyconn/README.md)** opens its own socket and serves up to
  256 connections on one thread with `epoll`, with no heap. It is proven never
  to panic, to make no system call outside a fixed list, and to read, write
  and close only the connections it accepted.
- **[`framework/`](framework/README.md)** is a demo of integration for the third
  question: a web framework in Rust, on Tokio, around the proven core, with
  modules for databases, search, sign-in, gRPC, events between services, sagas, scheduled jobs, limits for clients, files, an audit log whose chain of hashes shows changes, tools for AI assistants (MCP), several customers in one application whose data PostgreSQL itself keeps apart, pages that show what happens as it happens, HTML
  pages, metrics that warn of leaks, with dashboards, one page with the health of all applications, and more. **It is unproven**, like every crate that it depends on, and
  has had no outside security review ([how to report a weakness](SECURITY.md)). Its modules are in
  [framework/README.md](framework/README.md#modules), and
  [docs/getting-started.md](docs/getting-started.md) starts a service with it.
  [`examples/expenses`](framework/examples/expenses/README.md) is a whole application built with it, for friends who share expenses.
  [`llms.txt`](llms.txt) is for language models that write one.

There is also `server/`, the experimental server in Rattle, whose I/O is not
proven. [`deploy/`](deploy/README.md) runs it in a container behind HTTPS.

## Use the framework from crates.io

`ironwire-core`, `ironwire-web` and `ironwire-test` are on crates.io. On
x86-64 Linux with glibc 2.34 or later, they need neither Bazel nor Rattle,
because `ironwire-core` brings the proven core already built:

    cargo add ironwire-core ironwire-web
    cargo add --dev ironwire-test

The program that `cargo build --release` makes is one file: the core is inside
it, byte for byte the library that was built from the proven crates. Copy it to a
server and start it ([what it needs there](framework/README.md#one-file-to-copy)).
Up to 0.15.0 it is two files: the program finds the library by its rpath or by
`LD_LIBRARY_PATH`. These crates are unproven Rust
around the proven core, like the rest of `framework/`.
On another system, build the core yourself and set `IRONWIRE_CORE_LIB_DIR`
([docs/publishing.md](docs/publishing.md)).
What is new in each version is in [CHANGELOG.md](CHANGELOG.md), and what to change in
your program in [docs/upgrading.md](docs/upgrading.md).

## Build

You need x86-64 Linux with AVX2, 16 GiB of RAM, Bazelisk installed as `bazel`,
and a Rattle toolchain: a prebuilt one (minutes) or your own (hours). Follow
[docs/setup.md](docs/setup.md), then:

    bazel build //crates/...         # compile AND check every proof
    bazel test  //crates/...

## Status and layout

The proven core is complete for HTTP/1.1 requests and for the heads of
responses. [ROADMAP.md](ROADMAP.md) has what was done in each phase and
[what comes next](ROADMAP.md#backlog).

| Folder | What is in it |
|---|---|
| `crates/` | the proven crates, and `crates/ironwire`, a thin unproven handler API |
| `oneconn/` | the server whose own I/O is proven |
| `manyconn/` | a proven server for many connections, with `epoll` |
| `server/`, `ffi/`, `framework/` | unproven code around the core |
| `bench/`, `corpus/` | comparison code, and the inputs for tests and benchmarks |
| `docs/` | [architecture](docs/architecture.md), trust boundary, specifications in plain English, benchmarks |

What changed is in [CHANGELOG.md](CHANGELOG.md), and what a version of the
framework promises in [docs/stability.md](docs/stability.md).

Proven and unproven code never mix. See [CONTRIBUTING.md](CONTRIBUTING.md) for
the rules that keep every claim here honest.

## License

Apache-2.0, see [LICENSE](LICENSE). Uses Rattle (Apache-2.0, Copyright 2026
Anthropic PBC), see [NOTICE](NOTICE).

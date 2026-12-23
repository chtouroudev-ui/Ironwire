# manyconn: a proven server for many connections

`manyconn` serves many HTTP/1.1 connections at once, on one thread. It
opens its own socket on `127.0.0.1:18192`, accepts connections, and waits
for all of them with `epoll`. It keeps up to 256 of them in a fixed table,
each with a 16 KiB buffer. It allocates nothing. It is the next step after
[`oneconn/`](../oneconn/README.md), which serves one connection that
systemd hands it.

`bazel build //manyconn` checks, with no admitted goal and no axiom of
ours:

- **It never panics.** The crate is `#![never_panics]`: no overflow, no
  index out of bounds and no failed `unwrap`, whatever the clients send
  and whatever the system calls answer.
- **It makes no system call outside a fixed list.** `main` has the limit
  `call_named "socket" ∪ "setsockopt_reuseaddr" ∪ "bind" ∪ "listen" ∪
  "epoll_create1" ∪ "epoll_ctl_add" ∪ "epoll_wait" ∪ "accept4" ∪
  "setsockopt_sndtimeo" ∪ "read" ∪ "write" ∪ "close" ∪ "clock_gettime"`.
  Each function that makes calls has its own, smaller limit. Rattle's
  threat model says that a limit on `main` is proved of the program's code
  and carries over to its executable. So it cannot open a file, start a
  process or connect anywhere.
- **It reads, writes and closes only connections it accepted.** Its IO
  clause, `specs.Allowed` in `specs/Lib.antt`, says that every `read`,
  `write` and `close` of the program is of a descriptor that an earlier
  `accept4` of the program gave. The listening socket and the `epoll`
  descriptor are opened before the first `accept4` and never closed, so
  Linux never gives their numbers to a connection: the server never reads,
  writes or closes them, nor its standard input or output.
- **Requests are read, routed and answered by proven code**, as in
  `oneconn`, whose answers and pure functions it shares:
  - `request::parse_request` reads each request: no ambiguous framing,
    chunked bodies, pipelining;
  - `router::dispatch` routes it;
  - the connection state machine of `lifecycle` decides what each
    connection does next.

`proofs/Guarantee.antt` pins this claim: the build fails if `main` loses
its mark, its IO clause or its limit. A check that it bites: making `take`
close the listening socket instead of the new connection, in an error path,
fails the build with the goal `sys_close-2-requires`.

### How it is proven

Each system call has a small function of its own (`sys_read`,
`sys_accept`, ...) whose IO clauses say that it keeps every call allowed
and every accepted descriptor accepted (`specs.Keeps`). `proofs/Lib.antt`
proves them with the lemmas of `proofs/Calls.antt`. The connection table
is `specs.Open`: every slot in use holds an accepted descriptor.
`proofs/Invariants.antt` keeps it as a loop invariant of `serve`, `take`
and `sweep`. Rattle's `auto` proves the rest.

## What is weaker than in oneconn

- **Not which connection.** The claim is that a descriptor was accepted,
  not that it is still open, nor that a slot reads the connection it was
  given. The table clears a slot when it closes it, but that is not
  proven.
- **A write can stall the loop.** Sockets are blocking. A read happens only
  after `epoll` says there are bytes, so it does not wait. But a write to a
  client that does not read waits until `SO_SNDTIMEO` (5 s), and every
  other connection waits with it. The answers are short (at most 256
  bytes), so this needs a client that sends many pipelined requests and
  reads none of the answers.
- **A fixed table.** The 257th connection at once is accepted and closed
  at once.

## What it does

The same routes and answers as `oneconn`:

| Request | Answer |
|---|---|
| `GET /` | `200`, a line of text |
| `GET /health` | `200`, `ok` |
| `GET /users/:id` | `200` and `{"id":N}` if `:id` is a number, else `400` |
| another path | `404` |
| a known path, another method | `405` |
| bytes that can be no request | `400`, then it closes |
| a request larger than 16 KiB | `413`, then it closes |

Time limits are checked at least every 500 ms (`epoll_wait`'s timeout):

- a connection with nothing for 10 s after its last answer is closed;
- a request not complete 30 s after its first byte gets `408`, and the
  connection is closed.

## Tried

On the Ubuntu machine (Intel i5-12400F, the container limited to 6 CPUs),
built with `-c opt`, clients and server on the same machine:

- **`bench/rust` `fuzz`** sent 50,000 mutated requests on 4 threads:
  0 failures, and the server was alive at the end. It never accepted a head
  that httparse refuses.
- **`conform`**: 22 of the 42 RFC cases are met. The others need what
  `oneconn` does not have either: a `Host` check, the routes `/echo` and
  `/query` for bodies and queries, `HEAD`, absolute-form targets, and the
  `414`, `501` and `505` answers of `server/`.
- **`connbench`**, 0 wrong answers on one thread:
  - with 64 keep-alive clients, about 265,000 requests per second. `server/`'s
    threads mode gives about 542,000 with all 6 CPUs;
  - with 200 clients, about 271,000;
  - with 300 clients, the 44 beyond the 256 slots were closed at once, so
    83 of 100,000 requests got no answer, as designed;
  - with a new connection for each request, about 18,700, the same as
    `server/`.
- **Memory:** about 4 MiB resident, all of it the fixed table and its
  buffers.

## Running it

```sh
bazel build -c opt //manyconn
bazel-bin/manyconn/manyconn
curl http://127.0.0.1:18192/users/7
```

The port and the address are constants in `src/main.rt`. It listens on
`127.0.0.1` only. Put a proxy in front for anything else, and for HTTPS.

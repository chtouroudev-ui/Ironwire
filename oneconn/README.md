# oneconn: a proven server for one connection

`oneconn` serves one HTTP/1.1 connection on file descriptors 0 (in) and 1
(out), then exits. It never opens, accepts or closes a socket: systemd
starts one copy per connection (`Accept=yes`), as inetd does, and gives it
the connection as its standard input and output.

It is the first Ironwire program whose own I/O is proven, not just what it
does to the bytes. `bazel build //oneconn` checks, with no admitted goal and
no axiom of ours:

- **It never panics.** The crate is `#![never_panics]`: no overflow, no
  index out of bounds, no failed `unwrap`, whatever the client sends.
- **Its system calls are reads and writes to descriptor 1, and nothing
  else.** `main` has the limit
  `limited_to (λ _. call_named "read" ∪ call_on "write" 1)`. Rattle's
  threat model says that such a limit on `main` is proved of the program's
  code and carries over to its executable.
- **Every read is of descriptor 0.** `main`'s IO clause,
  `always io { specs.Own specs.Allowed io.log }`, says that after each
  system call, every call so far was a read of descriptor 0 or a write to
  descriptor 1 (`specs/Lib.antt`). Rattle's limit language can name the
  descriptor of a write but not of a read, so this part rests on the IO
  clause, which the threat model says is checked of the code, not of the
  executable.
- **Requests are read, routed and answered by proven code.** Each request
  goes through `request::parse_request` (no ambiguous framing, chunked
  bodies, pipelining), `router::dispatch`, and the connection state machine
  of `lifecycle`, all proven total and equal to their specifications.

`proofs/Guarantee.antt` states the verdict's claim word for word, so the
build fails if `main` ever loses its mark, its IO clause or its limit.
Planted bugs are rejected by the build: a write to descriptor 2 in
`write_all`, a slice one byte past the head in `closes`, and a digit off by
one in `response::put_decimal`.

## What it does

It reads into a 64 KiB buffer. Each request is read by `parse_request`,
and what happens next is decided by `lifecycle`, the proven connection
state machine that `server/` uses too: answer a complete request, read
more, refuse, or close. It keeps the connection open as RFC 9112 says
(`connection::persistent`), closes it after an HTTP/1.0 request, and
answers at most 1,000 requests on one connection, the last with
`Connection: close`.

Requests are routed by `router::dispatch` on this table:

| Request | Answer |
|---|---|
| `GET /` | `200`, a line of text |
| `GET /health` | `200`, `ok` |
| `GET /users/:id` | `200` and `{"id":N}` if `:id` is a number (`router::param`, `parse_number`), else `400` |
| another path | `404` |
| a known path, another method | `405` |
| bytes that can be no request | `400`, then it closes |
| a request larger than 64 KiB | `413`, then it closes |
| the end of the input | it exits, status 0 |
| a failed read or write | it exits, status 1 |

It allocates nothing. Most answers are constants in the source, two of each
(one with `Connection: close`). The answer to `GET /users/:id` changes with
the id: its body, the status line, the fields and the `Content-Length` are
written into buffers on the stack (64 and 256 bytes) by the fixed-buffer
writers of the `response` crate (`put_all`, `put_decimal`, `put_status`,
`put_field`, `put_content_length`). Each is proven to write exactly the
bytes of the same spec as its `Vec` twin (`take k out ≡ take at out ++
specs.encode_status code reason`, and so on), and to give `None`, not a
panic, when the bytes do not fit. A `usize` id has at most 20 digits, so the
answer always fits; if it did not, the program would send a fixed `500` and
close. `put_decimal` was the one proof that needed new lemmas
(`crates/response/proofs/Fixed.antt`): what writing one byte with `set` does
to `take` and `drop` of the buffer.

## What is not covered

- **The runtime's calls.** Before `main`, Rattle's runtime makes a few
  calls of its own (`rt_sigaction`, `rt_sigprocmask`, `getrlimit`,
  `sysinfo`), and it ends the program with `exit_group`. The threat model
  leaves these out of every verdict. `strace -c` on one request shows them
  and the program's own `read` and `write`, and nothing else.
- **Time limits.** It makes no timer call, so a client that sends nothing
  holds its copy open. Put the limit outside it, in systemd
  (`RuntimeMaxSec=` on the service) or in a proxy in front.
- **How many copies run.** One process per connection; systemd's
  `MaxConnections=` on the socket bounds them.
- **The called crates' own limit.** To be called from `main`, `request`,
  `request_line`, `headers`, `body`, `connection`, `router`, `lifecycle` and
  `response` each state in `specs/Allows.antt` that their functions do no IO at all
  (`no_more`; only `router::compile` and `response`'s `push_` functions may
  allocate, and `oneconn` calls neither), and the build proves it.
- **The `Host` field.** Unlike `server/`, it does not check that an
  HTTP/1.1 request has exactly one `Host` field.

## Running it

With systemd, a socket unit and a service template:

```ini
# /etc/systemd/system/oneconn.socket
[Socket]
ListenStream=8080
Accept=yes
MaxConnections=256

[Install]
WantedBy=sockets.target
```

```ini
# /etc/systemd/system/oneconn@.service
[Service]
ExecStart=/usr/local/bin/oneconn
StandardInput=socket
StandardOutput=socket
RuntimeMaxSec=30
DynamicUser=yes
```

To try it without installing anything:

```
systemd-socket-activate -l 127.0.0.1:8080 --inetd -a bazel-bin/oneconn/oneconn
```

Or on a pipe: `printf 'GET / HTTP/1.1\r\nHost: a\r\n\r\n' | bazel-bin/oneconn/oneconn`.

## Speed

`scripts/oneconn-bench.sh` compares it with `server/`'s threads mode on the
same machine, with `bench/rust/src/bin/connbench.rs`. See
[docs/benchmarks.md](../docs/benchmarks.md#2026-12-22-a-proven-server-for-one-connection).

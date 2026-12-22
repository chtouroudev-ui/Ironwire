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
- **Requests are read by the proven parser.** Each request goes through
  `request::parse_request` (proven total and equal to its specification:
  no ambiguous framing, chunked bodies, pipelining).

`proofs/Guarantee.antt` states the verdict's claim word for word, so the
build fails if `main` ever loses its mark, its IO clause or its limit. A
planted bug (a write to descriptor 2 in `write_all`) is rejected by the
build.

## What it does

It reads into a 64 KiB buffer and answers each complete request in order:

| Input | Answer |
|---|---|
| a complete request (any method, any path, with or without a body) | `200 OK`, body `ok` |
| bytes that can be no request | `400 Bad Request`, then it exits |
| a request larger than 64 KiB | `400 Bad Request`, then it exits |
| the end of the input | it exits, status 0 |
| a failed read or write | it exits, status 1 |

The answer is fixed for now. Routing (`router::dispatch`), the connection
state machine (`lifecycle`) and written responses (`response`) are the
next step.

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
- **The parser crates' own limit.** To be called from `main`, `request`,
  `request_line`, `headers` and `body` each state in `specs/Allows.antt`
  that their functions do no IO at all (`no_more`), and the build proves it.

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

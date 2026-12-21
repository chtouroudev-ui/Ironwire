# Networking in Rattle: a study

The gate of phase 4 is that Rattle's network system calls are studied and
judged sufficient for the experimental server of phase 5. This is that
study, done on 2026-12-21 against Rattle commit `3237c14` (the one pinned
in `MODULE.bazel`).

## What Rattle offers

**`std::net`**, shaped like Rust's: `TcpListener` (`bind`, `accept`,
`incoming`, `local_addr`, `set_nonblocking`, `try_clone`), `TcpStream`
(`connect`, `connect_timeout`, `read`, `write`, `peek`, `shutdown`, read and
write timeouts, `set_nodelay`, `set_nonblocking`, `ttl`), `UdpSocket`,
IPv4 and IPv6 addresses, and a DNS resolver (`/etc/hosts`, then the servers
of `/etc/resolv.conf`). Address parsing and printing have AnTT specs
(`specs/System/Net.antt`). The socket methods themselves have no contract
about what goes over the wire, and they are `#[unconfined]`: only
unconfined code can call them, and only unconfined code can drop a socket.

**`std::os::linux`**: one function per Linux system call, with Linux's
arguments in Linux's order, among them `socket`, `accept4`, `recvfrom`,
`shutdown`, `poll`, `ppoll`, `epoll_create1`, `epoll_ctl_add` /
`_mod` / `_del`, `epoll_wait`, `epoll_pwait2`, `sendfile` and `splice`.
Each has a contract (`may_pass`) on its arguments, and a second contract,
the clauses named `io`, for a program that says which system calls it
makes. So readiness-based I/O (an event loop on `epoll`) is reachable,
through raw calls on buffers of bytes, without leaving Rattle.

**Threads**: `thread::spawn`, `thread::scope` and `Builder`, with
contracts: the result of a joined thread carries the postcondition of its
work (`promise_kept`). Locks and semaphores are in `library/os`.

**The x86-64 Linux model** (`x86-model/x86-user`) describes sockets,
`epoll` lists, `poll` and the other calls, with its limits listed in
`docs/COVERAGE.md` (for example, which socket families and options are
covered, and that `epoll` lists are followed only for files the process
made).

## A check on the server

A small unconfined program (not committed: it is not proven code nor a
comparison) bound `127.0.0.1:0`, started a client thread that sent
`POST /x HTTP/1.1`, a `Content-Length: 5` field and `hello`, accepted the
connection, read until `request::parse_request` answered `Complete`, wrote
a response and joined the client:

    complete: head 39 bytes, end 44
    client got 40 bytes

Its core was a dozen lines, the same as in Rust:

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    loop {
        let n = stream.read(&mut buffer[filled..]).unwrap();
        filled += n;
        match parse_request(&buffer[..filled]) { ... }
    }

So the proven parsers already run behind a real socket, with no glue.

## Verdict: sufficient

For the experimental server of phase 5, Rattle has what is needed:

- **Blocking sockets and threads** are enough for a first server, one thread
  per connection with read and write timeouts. This is the plan for phase 5.
- **`epoll` through `std::os::linux`** is there for a later event loop
  (phase 6), at the cost of handling raw buffers and descriptors.
- **The boundary is clear.** Socket calls are unconfined, so they cannot
  sit inside proven code by accident: the I/O loop is an unproven driver,
  and everything it calls on the bytes (parsing, framing, routing) is
  proven. That is the split the roadmap asks for. The `io` clauses of
  `std::os::linux` may later let some of the loop itself carry a contract.

**Limits to keep in mind**:

- No contract says what a socket read returns, so nothing is proven about
  the bytes before they reach the parsers. The parsers' proofs hold for any
  bytes, so that is fine.
- No TLS. A deployment puts a TLS terminator in front.
- No async runtime. Futures exist in `core`, but there is no executor.
- `epoll` needs hand-written encoding of `epoll_event` structures.

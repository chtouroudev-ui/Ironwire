# My application uses more and more memory

What to do, step by step. It needs [`ironwire-telemetry`](../framework/README.md#traces-and-metrics), and
from step 3 on [`ironwire-heap`](../framework/README.md#which-function-holds-the-memory). There is
[a small whole example](../framework/examples/recipes/src/bin/memory.rs).

## 1. Is it a leak?

Memory that grows is often none. After a start it grows while pools, caches and buffers fill, and with more
users. A leak goes on, at the same load, and never comes back.

An application with `Telemetry::start` looks at itself, and says so in its log:

```text
WARN something keeps growing, and may be a leak growing="tasks 310 -> 5120 (+1200.4 per hour)" hours="4.1"
     likely="tasks that never end: a `tokio::spawn` that waits for something without a time limit"
```

It says "may". It compares times with about as much to do, leaves out the first ten minutes, and waits until
the growth has gone on for three times as long as when it was seen first. It says it again after twelve hours, and
`what kept growing has stopped` when it is over.

| `likely` begins with | Look for |
|---|---|
| the name that you gave to `watch` | who should take from it: it is too slow, or has ended |
| events that are not sent | the broker, `/health`, and whether a relay runs |
| the consumer ... is slower | what its handler waits for; more instances |
| requests that hold their bodies | handlers without an end; `REQUEST_TIMEOUT_SECONDS` |
| clients that do not take their answers | long answers to slow clients |
| WebSockets, connections | clients that go without a word; `IDLE_TIMEOUT_SECONDS` |
| tasks that never end | `tokio::spawn` with a loop, or that waits for a channel or an answer without a time limit |
| threads that never end | `std::thread::spawn`, or a client that is made anew for each request |
| sockets, pipes, files that stay open | what is kept in a list, or held by such a task |
| a map, a list, a channel or a cache | go on with step 2 |
| not what the Rust code holds | step 5 |

No warning is no proof. It does not see what grows by less than `GROWTH_MEMORY_MB` (32) or `GROWTH_COUNT` (100) in
`GROWTH_WINDOW_HOURS` (72), what grows by less than a tenth of what it was in that time, or what kills the program before it has seen enough: with the settings as they are, that
takes about an hour.

The dashboard "Memory and leaks" of [the kit with Grafana](../framework/README.md#to-look-at-it) shows the same numbers over days, with
the growth per hour.

## 2. Say what you know

Only you know your own maps and channels. Give each that has no limit to `watch`:

```rust
let of_them = mails.clone();
let _watch = watch("mails to send", move || of_them.lock().unwrap().len());
```

It is in the metrics then, and a warning names it. Better still, give it a limit: `tokio::sync::mpsc::channel(1000)` and not
`unbounded_channel()`, and `ironwire-cache` and not a `HashMap`.

## 3. Ask who holds it

```rust
ironwire_heap::use_it!();                       // in main.rs, outside of all functions

ironwire_heap::measure()?;                      // after Telemetry::start
let manage = Manage::new("shop", "1").heap(ironwire_heap::profile);
```

Set `MANAGEMENT_TOKEN`, and leave the names of functions in the program (no `strip = true` in `Cargo.toml`). Then ask
twice, with an hour or a day of normal load between:

```console
curl -H "Authorization: Bearer $MANAGEMENT_TOKEN" http://127.0.0.1:8090/heap
```

The second answer has `What has grown since`, the largest first:

```text
== What has grown since ==

31.9 MiB in about 126 pieces
    <bytes::bytes_mut::BytesMut>::reserve
    <ironwire_web::connection::Connection<...>>::fill::{closure#0}
    <ironwire_web::connection::Connection<...>>::serve::{closure#0}
    ...
```

(This is the [example](../framework/examples/recipes/src/bin/memory.rs), shortened: it keeps the bodies of requests in a list.)

Read it from the top: the first name of your own code is where it was asked for. Who keeps it is often close by, but not
always there: a value can be made in one place and kept in another.

- **`ironwire_web::connection` is a body as it arrived.** A handler that takes `Bytes` or `String` gets that, and no copy: look for
  who keeps it.
- **A release build merges functions into their callers**, and then the name is that of a caller. With
  `debug = "line-tables-only"` under `[profile.release]` most are there again, some as `write in mails/src/main.rs`, and the program is larger. A function whose last act is to
  call another one can still be missing.
- It is a sample, about one allocation for each 512 KiB. Below some MiB, it is chance.
- What is large and does not grow is no leak.
- **The first profile keeps memory itself**: the names of the functions, some MiB, or some tens in a program with debug information
  (48 MiB were seen). It does so once. Compare numbers from after the first one.
- Ask at the same load, or it shows the requests of the moment.
- With `?format=pprof` it is a file for `go tool pprof`, which also draws it.

## 4. Repair it, and look again

Write a test that does the thing a thousand times, and looks at what `watch` was given. Then
`ironwire.allocator.allocated` has to be flat for as long as it took to see the growth.

## 5. If it is not the Rust code

`process.memory.usage` is all that the process has. `ironwire.allocator.allocated` is what Rust code holds.

- **Only the first grows.** The proven core, the TLS library, SQLite and the client for Kafka are C or C++, and ask for memory
  themselves. `/heap` does not see it. Which of them it is, tools for C say: `heaptrack`, or `valgrind --tool=massif`.
- **`ironwire.allocator.active` is much more than `allocated`.** Pages with little in them: many small things with a long life among
  others with a short one.
- **Neither grows, and the container is killed.** Its limit is too low for the largest moment. Look at the size of
  bodies (`MAX_BODIES_BYTES`), at the connections of the pool, and at answers that are made whole in memory.

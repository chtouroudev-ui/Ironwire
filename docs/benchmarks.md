# Benchmarks

Measured with `scripts/bench.sh` (`line`, `head`, `chunked` or `route` mode). Raw numbers, one line per round, are in
`docs/benchmarks/<date>/`. A result is only as good as its caveats, so read
them before quoting a number.

## Method

- **Inputs**: every file of `corpus/` (101 valid, 104 invalid request
  lines), each followed by an empty header block (`\r\n`), so that httparse,
  which parses a whole request head, can finish. Both parsers get the same
  bytes: 205 inputs, 6,378 bytes per round.
- **Rattle**: `parse_request_line`, built with `o3 = True`
  (`bench/rattle`). It reads only the request line.
- **Rust**: httparse 1.10.1, `Request::parse` with 16 header slots, release
  build with LTO (`bench/rust`), compiled by the same nightly rustc as
  Rattle's AnTT.
- **Timing**: each round parses all 205 inputs once and is timed as a whole
  with a monotonic clock (`Instant`). The tables give the median and 99th
  percentile over the rounds, divided by 205 to give a time per input, and
  the throughput at the median.

## 2026-12-21

Intel Core i5-12400F, Linux 7.0.0, rustc 1.99.0-nightly (2026-08-14), Rattle
`3237c14`, 20,000 rounds. Raw data: [`benchmarks/2026-12-21/`](benchmarks/2026-12-21/).

| Parser | Median per input | p99 per input | Throughput (median) |
|---|---|---|---|
| Rattle `parse_request_line` (proven) | 10.4 ns | 11.2 ns | 2,994 MB/s |
| httparse 1.10.1 | 14.1 ns | 14.6 ns | 2,211 MB/s |

### Caveats

- **Not the same work.** httparse parses the whole request head: after the
  request line it also looks for headers and the empty line that ends them,
  and it fills a header array. The Rattle parser stops after the request
  line's CRLF. This favours Rattle; a fair comparison will come with
  milestone 2 (headers).
- **Not the same rules.** The two parsers do not accept exactly the same
  inputs (for example, httparse is more lenient with some bytes in the
  target). This run did not compare their answers input by input, only
  their speed.
- **Small inputs.** Request lines here are short (31 bytes on average). The
  numbers say little about long targets.
- **Shared machine.** The server was running other workloads (load average
  around 4 on 12 threads), and no CPU pinning or frequency control was used.
  Expect a few percent of noise between runs.
- **One run.** These are the numbers of one run of the script, published as
  they came out.

## 2026-12-21, whole request heads

Same machine and toolchains, `scripts/bench.sh 20000 head`, 20,000 rounds.
Raw data: [`benchmarks/2026-12-21-heads/`](benchmarks/2026-12-21-heads/).

This time both parsers do the same work: each input is a whole request head
(request line, header block, empty line), from `corpus/heads/`: 62 valid
and 58 invalid heads, 50,578 bytes per round, 421 bytes per input on
average. The valid ones range from a bare `GET / HTTP/1.1` to browser-like
heads with 10 fields, a head with 100 fields and one with a 4 KB value.
Rattle runs `parse_head` (`crates/request`, proven); httparse runs
`Request::parse` with 100 header slots, the same limit as Rattle.

| Parser | Median per input | p99 per input | Throughput (median) |
|---|---|---|---|
| Rattle `parse_head` (proven) | 165.8 ns | 183.6 ns | 2,542 MB/s |
| httparse 1.10.1 | 158.8 ns | 173.5 ns | 2,655 MB/s |

**The proven parser is about 4% slower than httparse on whole heads.** That
is the honest number for now. The Rattle parser reads each byte one at a
time, with no SIMD; httparse uses SIMD (SSE4.2/AVX2) to skip over header
values. Phase 6 of the roadmap is where SIMD comes in.

### After SIMD (phase 6)

Same corpus, machine and command (`scripts/bench.sh 20000 head`), after
`parse_value` learned to skip field-vchars 16 bytes at a time
(`crates/headers`, `vchar_run`, proven to give the same answer as the byte
loop). Raw data: [`benchmarks/2026-12-21-heads-simd/`](benchmarks/2026-12-21-heads-simd/).

| Parser | Median per input | p99 per input | Throughput (median) |
|---|---|---|---|
| Rattle `parse_head` (proven, SIMD) | 74.2 ns | 82.9 ns | 5,677 MB/s |
| httparse 1.10.1 | 157.8 ns | 173.3 ns | 2,671 MB/s |

**The proven parser is now about twice as fast as httparse on whole
heads**, from 166 ns to 74 ns. The gain comes from long values: most of a
head's bytes are in its values, and a group of 16 needs two comparisons and
one bit mask. The request line and the field names are still read one byte
at a time. The caveats below still hold; in particular this run, like the
first, did not compare the two parsers' answers input by input (the Rattle
answers are the proven ones, and `crates/request/src/corpus.rt` checks them
on the same 120 heads).

### Caveats

- **Still not exactly the same rules.** httparse accepts some inputs that
  Rattle rejects, and the reverse (for example, the 8 KiB and 16 KiB limits
  are Rattle's). On invalid inputs they may stop at different bytes. This run
  did not compare their answers input by input.
- httparse returns the header names and values in an array; Rattle returns
  counts and positions, and the caller calls `parse_field` again to get each
  field. A caller that wants every field pays that second pass on top.
- Shared machine (load average about 1.5 on 12 threads), no CPU pinning, one
  run.

### The request-line run again

The same script in `line` mode, run right after with the new drivers,
gave 9.8 ns (Rattle) and 18.0 ns (httparse, 16 slots) per input, against
10.4 and 14.1 in the first run above. The Rattle number is stable; the
httparse number moved by more than a quarter with only a change of driver
code (the slot count became a const generic parameter). That is a reminder
that the line-only comparison measures little. Raw data:
[`benchmarks/2026-12-21-line-rerun/`](benchmarks/2026-12-21-line-rerun/).

## 2026-12-21, chunked bodies

Same machine and toolchains, `scripts/bench.sh 50000 chunked`, 50,000
rounds (a first run of 20,000 rounds gave the same medians, 42.2 and
40.2 ns, with a noisier p99). Raw data:
[`benchmarks/2026-12-21-chunked/`](benchmarks/2026-12-21-chunked/).

Each input is a whole chunked body, last chunk included, from
`corpus/chunked/` (`scripts/gen_chunked.py`, fixed seed): 20 bodies in one
small chunk, 20 streams of 2 to 40 small chunks, 10 bodies of 1 to 4
chunks of 1 to 16 KiB, and an empty body. 51 inputs, 226,637 bytes per
round. There are no trailers and no extensions, so both parsers read the
same thing. Rattle runs `parse_chunked` (`crates/body`, proven); the Rust
side runs `httparse::parse_chunk_size` in the loop a server would write
(size line, skip the data, check the CRLF, stop at the last chunk and its
empty line). Both return the same checksum.

| Parser | Median per input | p99 per input |
|---|---|---|
| Rattle `parse_chunked` (proven) | 42.0 ns | 45.8 ns |
| httparse 1.10.1 `parse_chunk_size` loop | 39.6 ns | 42.1 ns |

**The proven decoder is about 6% slower.** Neither reads the data bytes,
only the size lines and the CRLF after each chunk, so the time depends on
the number of chunks, not on the body size; a throughput in MB/s would mean
nothing here and is left out.

### Caveats

- **Not the same rules.** `httparse::parse_chunk_size` accepts chunk
  extensions and spaces before them, which Rattle rejects; the Rust loop
  here does not read trailers, which Rattle checks with `parse_block`.
  Neither shows up in this corpus.
- **The Rust loop is ours**, about 25 lines in `bench/rust/src/main.rs`; a
  real server's loop may be slower or faster.
- Shared machine, no CPU pinning, one run published as it came out.

## 2026-12-21, routing

Same machine and toolchains, `scripts/bench.sh 20000 route`, 20,000
rounds. Raw data: [`benchmarks/2026-12-21-route/`](benchmarks/2026-12-21-route/).

The table is a small REST API of 25 routes, 0 to 3 parameters each
(`corpus/routes/table.txt`); the inputs are 200 requests
(`corpus/routes/requests.txt`, `scripts/gen_routes.py`, fixed seed): 150
that hit a route, 25 whose path matches only with another method (405) and
25 that match nothing (404). Rattle runs `router::dispatch` (proven) on the
table as text; the Rust side runs [matchit](https://github.com/ibraheemdev/matchit)
0.9.2, the radix-tree router used by axum, with the methods of each pattern
kept in a small list beside it.

| Router | Median per request | p99 per request |
|---|---|---|
| Rattle `dispatch` (proven) | 349.2 ns | 393.7 ns |
| matchit 0.9.2 | 23.7 ns | 25.1 ns |

**The proven router is about 15 times slower.** That is the cost of its
design, not of the proof: `dispatch` reads the table line by line for every
request, and compares each pattern segment by segment, so its time grows
with the number of routes and with where the matching route is. matchit
builds a radix tree once and walks it in time that depends on the path
only. A proven tree (or a table compiled once into an index) is work for
phase 6; for a table of 25 routes, 0.35 µs per request is still small next
to a network round trip.

**After SIMD (phase 6).** `until`, which finds the end of each line, now
compares 16 bytes at a time (`Simd<u8, 16>`, proven in
`crates/router/proofs/Fast.antt` to give exactly `specs.until`). Same
command: Rattle `dispatch` 270.9 ns (p99 304.4 ns), matchit 25.3 ns (p99
26.6 ns). That is 22% faster, still about 11 times slower than matchit: the
time goes into reading every line, which only an index built once can
avoid. Raw data: [`benchmarks/2026-12-21-route-simd/`](benchmarks/2026-12-21-route-simd/).

**With an index (phase 6).** `compile` builds, once, four numbers per line
of the table (bytes to the next line, line length, method length, number of
`/` in the pattern). `dispatch_indexed` reads those instead of searching
each line, and skips without matching a route whose number of `/` differs
from the path's: `crates/router/proofs/Index.antt` proves that such a route
cannot match, so the answer is exactly `dispatch`'s. Before timing, the
driver checks that both give the same answer on all 200 requests. Same
command: Rattle 65.3 ns (p99 99.3 ns), matchit 23.6 ns (p99 25.3 ns), so
**2.8 times slower, from 14.7 times** at the start. Raw data:
[`benchmarks/2026-12-21-route-index/`](benchmarks/2026-12-21-route-index/).
The remaining gap is a tree: matchit goes straight to the candidate routes,
while the index still visits every line, if only for a few comparisons.

**Segments compared in one pass (2026-12-22).** A copy of
`dispatch_indexed` in plain Rust, timed on the same corpus (63 ns, as fast
as the Rattle build), showed where the time went. Counting the path's `/`
takes 7 ns and visiting the 25 lines of the index 14 ns. The rest goes to
matching about 3.5 routes per request, at 12 ns each, because
`match_route` cut both segments with `seg_len`, reading each to its end,
before comparing them. Checking the method first and counting `/` 16
bytes at a time saved nothing measurable. Comparing a literal segment in
one pass that stops at the first byte that differs (`seg_eq`) took the
copy from 67 ns to 49 ns. It has to hand back the length it found: a
version that cuts the segments again after a match, which was easier to
prove, was back at 61 ns.

`match_route` now does that, with no change to its spec. The spec of the
comparison mirrors the code (`specs.seg_go`), and `proofs/Segment.antt`
proves by hand that it says the same as `same` on the two segments that
`seg_len` cuts, so that `walk_eq`, the walk with that comparison, is
`walk`. No proof is admitted. Two planted bugs were rejected: a path
segment allowed to go on after the pattern's ended, and an offset one byte
short in the path. One detail of the code is there for the checker. The
two ways a turn can go on (a parameter, a literal segment) each end the
turn on their own, with `continue`. When they joined after the `if`, its
tactic did not prove the invariant, although each way alone passed.

Same command, the old and the new build one after the other on the same
machine (load average about 10 to 17): Rattle 65.8 to 69.2 ns before,
**51.1 to 51.5 ns after** (p99 56.6 to 58.1 ns, from 73.6 to 146.3 ns);
matchit 23.5 to 24.6 ns. That is **2.2 times slower than matchit, from
2.8**, and about 25% faster. Raw data (one of the runs):
[`benchmarks/2026-12-22-route-seg/`](benchmarks/2026-12-22-route-seg/).
The server's load test, the conformance cases, the fuzzer and the Rust
tests of `framework/` (which call the router through `ffi/`) pass
unchanged.

### Caveats

- **Not the same rule for methods**, and the two answered one request in
  200 differently. Rattle takes the first line whose pattern *and* method
  match, reading on past a route whose method differs; matchit picks the
  most specific pattern, then looks at its methods. For `PUT /users/me`,
  Rattle reads past `GET /users/me` and finds `PUT /users/:id`; matchit
  stops at `/users/me` and answers 405. The checksums differ by exactly
  that request.
- matchit also returns the parameters, which costs a little; `dispatch`
  returns where the pattern is, and the caller calls `param` for each one.
- Shared machine, no CPU pinning, one run published as it came out.

**The first level of a tree (2026-12-23).** The index now has six numbers
per line: the four above, and the key of the pattern's first segment (its
length and first byte, or 0 when it is a parameter). `dispatch_indexed`
skips, without matching, a route whose first segment is a literal that the
path's first segment cannot equal. `proofs/Index.antt` proves that such a
route does not match (`skip-key`), so the answer is still exactly
`dispatch`'s; a planted bug, a skip that forgot parameters, was rejected.
`scripts/bench.sh 20000 route`, the new and the old build twice each, one
after the other: Rattle **49.4 to 49.6 ns** against 51.5 to 53.8 ns before,
matchit 23.5 to 25.7 ns. Only about 5% faster: on this table most routes
that pass the old test share their first segment (`/users`, `/orgs`), and
the loop still reads every line of the index. A tree that jumps over the
routes of another first segment would remove that walk.

**The second level: jumps (2026-12-23).** The index now has eight numbers
per line: also how many lines in a row, from this one, share its key, and
how many bytes they take. When the key is a literal that the path's first
segment cannot equal, `dispatch_indexed` jumps over the whole group in one
step. `proofs/Jump.antt` proves that the spec goes past such a group
without a change (`lookup-jump`), and that the index after the jump is the
index of the rest of the table (`index-jump`). The tactic does not chain
these through the loop, so two goals of `dispatch_indexed` are answered by
hand in `proofs/Lib.antt`. A planted bug, a jump that forgot that a key of
0 is a parameter, was rejected. `compile` now takes a time that grows with
the square of the routes that share a key, once at start.

On the benchmark table it changes nothing measurable: the new and the old
build were within 2 ns of each other (the server was busy with other work
that evening, so both were slower than above: 62 to 64 ns, matchit 30 ns).
The 25 routes have only two big groups, and the walk was already cheap. On
a larger table, generated for this test by `scripts/gen_routes_big.py` (110 routes, 12 resources of 9
routes each, 200 requests, 1 in 5 that match nothing), it is **56 ns
against 89 ns** before, twice each, about 37% faster.

## 2026-12-21, the server under load

`scripts/load.sh CONNECTIONS REQUESTS` starts the experimental server
(`server/`, unproven I/O around the proven crates) and drives it with
`bench/rust/src/bin/load.rs` on the same machine: keep-alive clients that
check every status code (a mix of `GET /`, `GET /users/N`, `POST /echo`
with a fixed body and with a chunked one, `GET /search?q=…`, and a 404),
then abusive clients (random bytes, CL.TE smuggling, chunk extensions,
70 KB heads, requests cut in the middle), then the keep-alive clients
again, with `/health` checked after each run. Raw output:
[`benchmarks/2026-12-21-load/`](benchmarks/2026-12-21-load/).

| Run | Requests | Wrong answers | Requests/s | p50 | p99 |
|---|---|---|---|---|---|
| 64 connections | 1,280,000 | 0 | 992,456 | 52 µs | 145 µs |
| 64 connections, after abuse | 1,280,000 | 0 | 1,022,973 | 53 µs | 121 µs |
| 512 connections | 25,600,000 | 0 | 722,858 | 651 µs | 1,186 µs |
| 512 connections, after abuse | 25,600,000 | 0 | 693,425 | 669 µs | 1,233 µs |

Under abuse, every request that was invalid got 400 (81,760 with 512
clients), every request cut in the middle got no answer once the client
hung up, and nothing else happened; `/health` answered 200 after every
run. The server's resident memory stayed between 280 kB and 1 MB.

**This meets the gate of phase 5** (the server is stable under local
load), with these caveats:

- The load generator runs on the same 12-thread machine and takes much of
  the CPU (load average above 400 at the end of the 512-connection runs),
  so these numbers say how the pair behaves, not how fast the server alone
  is. The worst latency, 0.39 s, comes from that crowding.
- The requests are small and the handlers trivial: this measures parsing,
  routing and the socket loop, not an application.
- One run of each, published as it came out; no comparison with another
  server yet.

### Threads or an event loop

The server has a second mode, `server ADDRESS epoll WORKERS`
(`server/src/events.rt`): a few worker threads, each with its own `epoll`
list, nonblocking sockets, at most 4,096 connections per worker, and idle
connections closed after 10 s by a sweep instead of a time limit per
socket. Same load test, `scripts/load.sh CONNECTIONS REQUESTS epoll
WORKERS`; raw output in the same folder (`summary-epoll-*.txt`).

| Mode | Connections | Requests/s | p50 | p99 | Worst | Wrong |
|---|---|---|---|---|---|---|
| a thread per connection | 64 | 992,456 | 52 µs | 145 µs | 8.5 ms | 0 |
| `epoll`, 4 workers | 64 | 721,952 | 74 µs | 177 µs | 2.2 ms | 0 |
| `epoll`, 8 workers | 64 | 926,893 | 40 µs | 133 µs | 69 ms | 0 |
| a thread per connection | 512 | 722,858 | 651 µs | 1,186 µs | 258 ms | 0 |
| `epoll`, 4 workers | 512 | 641,660 | 734 µs | 1,005 µs | 24 ms | 0 |

With the load generator on the same machine, the two modes are close: the
event loop does not make the proven parsers faster, it changes what a
connection costs. With 512 connections it holds 4 threads instead of 512,
and its worst latency was ten times lower (24 ms against 258 ms); in
exchange each connection keeps a 64 KiB buffer on the heap, so the
resident memory grew to 13 MB, against under 1 MB for the threads whose
buffers go away with them. Under abuse both modes behaved the same, and
`/health` answered after every run. One run each, same caveats as above.

### Phase 7: the server on proven responses

From phase 7 the server routes with the route index (`dispatch_indexed`),
decides whether to keep a connection with `connection::persistent`, and
writes every status line, header field and `Content-Length` with
`crates/response`. Same load test, 64 connections, one run each; raw
output in [`benchmarks/2026-12-21-load-phase7/`](benchmarks/2026-12-21-load-phase7/).

| Mode | Run | Requests/s | p50 | p99 | Wrong |
|---|---|---|---|---|---|
| a thread per connection | first | 1,026,310 | 52 µs | 118 µs | 0 |
| a thread per connection | after abuse | 1,006,781 | 52 µs | 145 µs | 0 |
| `epoll`, 4 workers | first | 673,154 | 72 µs | 182 µs | 0 |
| `epoll`, 4 workers | after abuse | 764,008 | 74 µs | 162 µs | 0 |

The proven writers cost nothing visible next to the earlier runs; with
the load generator on the same machine, differences of this size are
within the noise.

### Phase 9: the connection machine

From phase 9 every decision on a connection (answer, read, 400, 413,
close) comes from the proven machine of `crates/lifecycle`, and a
connection carries at most 1,000 requests: the load generator now
connects again when the server closes, as a client would. Same test, one
run each; raw output in
[`benchmarks/2026-12-22-load-phase9/`](benchmarks/2026-12-22-load-phase9/).

| Mode | Run | Requests/s | p50 | p99 | Wrong |
|---|---|---|---|---|---|
| a thread per connection | first | 954,633 | 60 µs | 171 µs | 0 |
| a thread per connection | after abuse | 994,134 | 60 µs | 125 µs | 0 |
| `epoll`, 4 workers | first | 654,355 | 88 µs | 238 µs | 0 |
| `epoll`, 4 workers | after abuse | 765,983 | 78 µs | 172 µs | 0 |

The rates match phase 7 within the noise, with a new connection every
1,000 requests.

With the access log (off) and the graceful stop added, on a quiet
machine (raw output in
[`benchmarks/2026-12-22-load-phase9-stop/`](benchmarks/2026-12-22-load-phase9-stop/)):

| Mode | Run | Requests/s | p50 | p99 | Wrong |
|---|---|---|---|---|---|
| a thread per connection | first | 959,262 | 60 µs | 159 µs | 0 |
| a thread per connection | after abuse | 1,000,799 | 60 µs | 122 µs | 0 |
| `epoll`, 4 workers | first | 764,665 | 78 µs | 170 µs | 0 |
| `epoll`, 4 workers | after abuse | 750,813 | 80 µs | 177 µs | 0 |

## 2026-12-21, the head parser called from Rust

What it costs to call `parse_head` from Rust through `libironwire_core.so`
(`ffi/`, `framework/ironwire-core`), instead of from Rattle.
`scripts/bench-core.sh 20000`, on the 120 heads of `corpus/heads/`. Native
Rattle, the library and httparse take turns, three times. Raw data and the
summary: [`benchmarks/2026-12-21-core/`](benchmarks/2026-12-21-core/).

| Call | Median per call, each turn | p99, each turn |
|---|---|---|
| native Rattle | 74.9, 75.0, 74.7 ns | 100, 84, 102 ns |
| from Rust, through the library | 88.6, 89.3, 88.3 ns | 101, 99, 162 ns |
| from Rust, with an empty slice | 15.2, 15.2, 15.3 ns | 17, 17, 17 ns |
| httparse 1.10.1 | 167.3, 170.1, 162.1 ns | 199, 186, 177 ns |

So crossing into Rattle costs about 14 ns per call, 18% more on these heads.
A call looks up the thread's record, changes stacks and comes back. On short
inputs that is most of the time: exporting many small functions, each called
once per field, would cost more than one call that does the whole work.

On several threads at once, the mean per call on each thread is 88 ns with
1 thread, 97 ns with 4 and 164 ns with 12. The machine has 6 cores that run
two threads each; we did not measure how much of the last number is that and
how much is the library.

**Under load.** `scripts/load-core.sh 64 200000 10`: a Tokio server on
loopback answered 128,000,000 requests, each answer compared with
`expected.tsv`, and 640,000 abusive connections (invalid heads, random
bytes, cut heads, heads sent byte by byte, heads over the limits). None was
wrong. The server's memory was 7.4 MB after the first pass and 7.6 MB after
the tenth. The output is in `load.txt`. Its 1.5 to 2.9 million requests per
second say little: the requests are pipelined, the server does nothing but
parse, and the load generator runs on the same machine.

### What short-lived threads cost

At its first call, a thread that Rattle did not start gets a Rattle stack:
8 MiB of address space and about two memory mappings, which go when the
thread ends. We found no leak: after 20,000 more of them the process has as
many mappings as before (`tests/memory.rs`). But threads take longer to end. In
one experiment, Tokio's blocking threads ended after 1 ms without work while
other threads also came and went; up to about 1,600 threads were then
waiting to end, with up to 24,000 mappings, against about 600 with the same
threads and no call. All of it was given back at the end. With Tokio's
default of 10 s, or with one of the two loads alone, this did not happen.

If a stack cannot be mapped, Rattle ends the process rather than give an
error. So a server should call from threads that live long, such as Tokio's
workers.

### Caveats

- The machine runs other services. An earlier run, right after the load
  test, was much noisier (native Rattle's own median went from 82 to 165 ns),
  so we ran it again once the load average was under 1.
- The two rows from Rust include the wrapper's checks of the answer.

## 2026-12-22, fuzzing the server

`scripts/fuzz.sh CASES THREADS MODE` starts the experimental server and
runs `bench/rust/src/bin/fuzz.rs` against it. Each case takes one of nine
valid requests (some pipelined, some with a body, one chunked), applies one
to four random mutations (flipped, inserted, deleted, moved or swapped
bytes, inserted CR, LF, NUL or a field such as a second `Content-Length`
or `Transfer-Encoding`, a cut end), sends it on a new connection in one to
three writes, and reads until the server closes. A case fails if the server
does not close within 3 s, if what it sent is not a sequence of whole
responses (status line, CR LF line ends, one `Content-Length`, exactly that
many bytes of body, nothing after), if a status is one it never gives, or
if `GET /health` fails afterwards (checked every 1,000 cases).

Four runs of a million cases each, two per mode, with different seeds; raw
output in [`benchmarks/2026-12-22-fuzz/`](benchmarks/2026-12-22-fuzz/):

| Run | Accepted | Refused (400, 413) | Closed without an answer | Failures |
|---|---|---|---|---|
| threads, seed 1 | 179,112 | 686,155 | 134,733 | 0 |
| epoll, seed 2 | 178,108 | 686,459 | 135,433 | 0 |
| threads, seed 3 | 178,152 | 686,639 | 135,209 | 0 |
| epoll, seed 4 | 178,454 | 686,719 | 134,827 | 0 |

The server was alive after each run, with 0.7 MB (threads) or 6.6 to
6.9 MB (epoll) of memory. In about 3% of the cases httparse accepts a head
that the server refuses (Ironwire is stricter, as designed: for example
it refuses a bare LF, obsolete line folding and a field name followed by a
space); in none did the server accept a head that httparse refuses.

To check the checker, we made the server write one stray byte after each
answer to a `POST`: 331 of 5,000 cases failed, with the stray byte shown.

The fuzzer is not coverage-guided: it finds what random mutations of nine
requests reach, which the proofs of the parsers already cover; what it
tests is the unproven server around them.

## 2026-12-22, HTTP/1.1 conformance

`scripts/conform.sh` starts the experimental server in each mode and runs
`bench/rust/src/bin/conform.rs`: 38 cases, each from a section of RFC 9112
or RFC 9110, with the level of its requirement. Each case sends one input,
reads for up to 700 ms, and checks the statuses, a body where it matters,
and whether the server closed; every case also checks that an answer with
`Connection: close` is the last one and is followed by a close. Output in
[`benchmarks/2026-12-22-conformance/`](benchmarks/2026-12-22-conformance/).

The first run found four MUSTs not met, and this change fixes three of
them in the server (not in the proven crates):

- An HTTP/1.1 request without `Host`, or with two, was served; it now gets
  400 (RFC 9112, section 3.2).
- An absolute-form target (`GET http://a/health`) got 404; it is now
  routed by its path (section 3.2.2).
- A request line over 8 KiB got 400; it now gets 414 (section 3).

`HEAD` (RFC 9110, section 9.3.2) is now answered as `GET` without a body.
The run also showed that the first fix wrote `Connection: close` and then
kept the connection open; the 400 for `Host` now leaves the connection as
it was.

Now, in both modes, 32 of 38 cases are met. Not met:

| Level | Section | Case | Why |
|---|---|---|---|
| MUST | 9112 7.1.1 | unknown chunk extensions are ignored | `crates/body` refuses every extension, on purpose since milestone 3; accepting them needs a change of its spec and proofs |
| SHOULD | 9112 2.2 | an empty line before the request line is ignored | the proven request-line parser starts at the first byte |
| SHOULD | 9110 2.5 | HTTP/1.2 is answered as HTTP/1.1 | the parser knows only 1.0 and 1.1 |
| SHOULD | 9110 9.1 | an unknown method gets 501 | the router answers 405 for every method that no route has |
| MAY | 9110 15.6.6 | HTTP/2.0 gets 505 | 400 |
| MAY | 9110 8.6 | a list of the same `Content-Length` is accepted | refused, like every other repeated length |

Not checked here: the `Date` field (RFC 9110, section 6.6.1), which the
server does not send and the proxy of `deploy/` adds.

After the change, the load test (0 wrong, about 950k to 990k req/s in
threads mode and 717k to 759k in epoll mode) and 300,000 fuzz cases per mode
(0 failures) pass as before.

### Follow-up: every MUST met

A second change closed the remaining gaps that could be closed cleanly:

- **Chunk extensions** (RFC 9112, section 7.1.1, MUST) are now skipped by
  the proven `body::chunk_size`, strictly: `;` right after the digits, then
  only VCHAR, SP or HTAB up to CRLF, at most 4,096 bytes in the line. A
  bare CR or LF in an extension is still `Invalid`, since that is how
  extensions are used to smuggle requests. The spec and its proofs changed
  with the code, with no admitted proof; `proofs/NoSmuggling.antt` did not
  need to change. Two planted bugs were rejected by the checker: letting LF
  into an extension, and dropping the 4,096-byte limit.
- **An empty line before a request** (section 2.2, SHOULD) is skipped by
  the server, one per request.
- **501** for a method that no route has (RFC 9110, section 9.1, SHOULD),
  looked up only when no route matched, so found routes pay nothing; **505**
  for `HTTP/2.0` and other major versions (section 15.6.6, MAY).

Four cases were added (an empty line between pipelined requests, two empty
lines, a bare LF in an extension, a 5,000-byte extension). In both modes
40 of 42 cases are met now, and every MUST:

| Level | Section | Case | Why not |
|---|---|---|---|
| SHOULD | 9110 2.5 | HTTP/1.2 is answered as HTTP/1.1 | the proven request-line parser knows only 1.0 and 1.1; changing that is a change of its spec |
| MAY | 9110 8.6 | a list of the same `Content-Length` is accepted | refused, like every other repeated length, on purpose (`proofs/NoSmuggling.antt` counts fields) |

The load generator's abusive clients now send a bare LF in a chunk
extension instead of a valid extension. The Rust tests of `framework/`
pass with the new library (one assertion changed: `5;x=y` is now a size
line of 5).

## 2026-12-22, `ironwire-web`

`framework/ironwire-web` is a web framework in Rust (Tokio, `http`, `serde`)
that calls the proven crates through `ffi/`. Its demo
(`examples/demo.rs`) has the routes of `server/src/app.rt`. Raw output in
[`benchmarks/2026-12-22-web/`](benchmarks/2026-12-22-web/).

### Correctness under load

`scripts/load-web.sh 64 200000 3`: three passes of keep-alive clients,
abusive clients, and both at once. The load generator reads the answers with
httparse, and checks the status and the whole body of each.

| Clients | Sent | Wrong |
|---|---|---|
| keep-alive: groups of 1 to 16 pipelined requests, sized and chunked bodies up to 200 KB, 400, 404 and 405 among them | 76,800,000 requests | 0 |
| abusive: random bytes, two body lengths, bad chunks, heads and bodies over the limits, cut requests, byte by byte, a bad request after good ones, hanging up on the answers | 384,000 connections | 0 |

Memory was 4 MB at the start, 40 MB at the highest and 28 to 30 MB between
passes, with no growth from pass to pass. A stop under load took 11 ms, and the
server logged no error.

`scripts/conform-web.sh` runs the cases and the fuzzer of the experimental
server against this one. The result is the same, 40 of 42 cases and every MUST,
since the same parsers decide. 400,000 mutated requests gave no failure, and no
head was accepted that httparse refuses. Extensions and leading zeros of chunk
sizes are limited to 16 KiB per body, so that a client cannot send them for
ever with hardly any data.

### Speed and memory next to `server/`

`scripts/bench-web.sh`: the load generator of `scripts/load.sh` against each
server in turn, on the same 12-thread machine, 3 rounds of 6.4 million
requests, every answer checked, 0 wrong. Medians:

| Server | Connections | Requests/s | p50 | p99 | CPU per request | Memory at most |
|---|---|---|---|---|---|---|
| `server/`, a thread per connection | 64 | 921,718 | 65.9 us | 131.8 us | 6.8 us | 7 MB |
| `server/`, epoll, 4 workers | 64 | 716,234 | 70.6 us | 195.3 us | 5.5 us | 8 MB |
| `server/`, epoll, 12 workers | 64 | 920,396 | 24.7 us | 759.5 us | 7.0 us | 14 MB |
| **`ironwire-web`**, 12 workers | 64 | **499,220** | 107.5 us | 440.9 us | 11.0 us | 13 MB |
| `server/`, a thread per connection | 512 | 730,639 | 459.8 us | 1,121.1 us | 8.6 us | 55 MB |
| `server/`, epoll, 4 workers | 512 | 645,980 | 774.8 us | 1,464.8 us | 6.1 us | 45 MB |
| `server/`, epoll, 12 workers | 512 | 941,665 | 12.3 us | 4,937.2 us | 6.8 us | 50 MB |
| **`ironwire-web`**, 12 workers | 512 | **598,412** | 754.2 us | 2,200.2 us | 12.6 us | 21 MB |

So the framework answers about half to nine tenths as many requests as the
experimental server, for about twice the processor time. That pays
for what the server does not do: a task per connection that any worker can run, a
time limit on each request, a request ID in the response and the log, a `Date`,
typed arguments, middleware, and a handler that can wait for a database. Without
a network, a request costs 1.5 to 2.2 us in the framework; the rest is the
kernel and Tokio's scheduling.

### Caveats

- The clients run on the same machine and take a good part of its processor.
- The machine runs other services and other jobs. We waited until it
  was idle for a minute, but could not reserve it. The load average in the raw
  output is still that of our own load test.
- The log was off, for both. With it on, a line per request costs more.

## 2026-12-22, `ironwire-data`: the sample application under load

`framework/examples/crud` (SeaORM, 10 connections) on PostgreSQL 17.6 in a
container on the same machine. Each client of `load_crud`
(`scripts/test-data.sh`) creates items, reads, changes and deletes them, moves
stock in transactions, and sends duplicates and invalid bodies; all sell from
one shared item, of which there is half of what they ask for. The generator
compares every answer with what it must be, and at the end reads the whole
table. Raw output in [`benchmarks/2026-12-22-data/`](benchmarks/2026-12-22-data/).

| Clients | Requests | Wrong | Requests/s | Memory at most |
|---|---|---|---|---|
| 64, three runs | 2,784,000 | 0 | 24,494 to 25,539 | 18 MB |
| 256 | 928,000 | 0 | 23,559 | 28 MB |
| 64, each commit on the disk | 46,400 | 0 | 761 | 15 MB |

Exactly the stock was sold in every run. In all but the last,
PostgreSQL does not wait for the disk at a commit (`synchronous_commit=off`):
the disk of this machine confirms some 85 writes per second (`pg_test_fsync`),
which is then all that one measures. About half of the requests write, and
the sales wait for each other, so these numbers say nothing about other
frameworks; the table below is there for that.

## 2026-12-22, `ironwire-data`: one round trip per statement

SQLx 0.9 sends a `Sync` and waits for the answer whenever its pool gets a
connection back. `&Database` hands a connection whose statement has ended
well straight to the next statement instead (`framework/ironwire-data/src/lease.rs`).
This compares `framework/examples/bench-crud` before (`031334e`, on
`db.pool()`) and after (on `&db`), with `scripts/bench-data.py`: one core
for the application, two for PostgreSQL 16, one for `wrk`, 64 connections, a
pool of 10, 4 rounds in turn, medians, on an i5-12400F. Raw output, and the
scripts of the other measurements, in
[`benchmarks/2026-12-22-round-trip/`](benchmarks/2026-12-22-round-trip/).
Those scripts expect the two builds in `dist/before` and `dist/after`, and
`idle.py` in `dist/tools`.

| Scenario | Before, requests/s (min to max) | After | Change | p50 ms | p99 ms | CPU µs/request | Errors |
|---|---|---|---|---|---|---|---|
| health | 172,894 (172,617 to 173,451) | 172,238 (170,585 to 173,551) | -0% | 0.37 → 0.37 | 0.42 → 0.42 | 5.8 → 5.8 | 0 |
| get | 50,235 (49,361 to 50,450) | 67,257 (66,970 to 67,517) | +34% | 1.27 → 0.96 | 1.39 → 1.06 | 19.9 → 14.8 | 0 |
| list | 27,801 (27,596 to 27,986) | 33,806 (33,637 to 34,191) | +22% | 2.29 → 1.90 | 2.45 → 2.08 | 35.9 → 29.5 | 0 |
| update | 46,531 (45,772 to 46,607) | 61,932 (61,463 to 62,166) | +33% | 1.37 → 1.04 | 1.49 → 1.15 | 21.5 → 16.1 | 0 |
| create | 47,023 (39,419 to 47,448) | 62,717 (62,105 to 62,866) | +33% | 1.35 → 1.02 | 1.48 → 1.13 | 21.1 → 15.9 | 0 |

No request failed. In `strace`, 200 requests on a pool of one connection
took 400 sends to PostgreSQL before, and 203 to 211 after: one prepared
statement each, and a `Sync` alone when a connection goes back to SQLx,
which it does at least every 10 ms.

- **All cores** (12 threads, everything shares them, medians of 3 rounds): 49%
  more reads, 31% more lists, 40% more updates, 33% more creates; p99 is lower too.
- **One client at a time can be slower.** Through Docker's network, with
  cores that may sleep, one client that asks again at once got 12,118, 6,358 and
  6,752 reads per second, instead of 11,528, 11,290 and 12,411. With the cores
  kept awake, the same got 14,556 to 15,051 instead of 13,013 to 13,374. Our
  explanation, which fits both but which we did not prove: the second round trip
  also kept the processor from its deep sleep, which takes 220 µs to leave on
  this one. With PostgreSQL next to the application, at 20 to 200 requests per
  second, we saw no clear difference.
- **SeaORM and `db.pool()` do not gain.** When they and `&db` share a pool
  that is too small, everyone waits in the queue of SQLx, as before: ten rounds
  each with 40 clients on 4 connections gave the same rates, within the noise
  of 25% between rounds.
- These numbers come from another machine than those of the five stacks
  below, and cannot be compared with them.

## 2026-12-22, a proven server for one connection

[`oneconn/`](../oneconn/README.md) serves one connection on descriptors 0
and 1 and exits, one process per connection, started by systemd
(`Accept=yes`). Its build proves that it never panics and that its own
system calls are reads and writes to descriptor 1 (every read of
descriptor 0, by its IO clause). It answers every complete request with a
fixed `200 OK`, after `parse_request` reads it, so it does less work per
request than `server/`, which routes and writes the answer with the proven
response writers.

`scripts/oneconn-bench.sh` runs both on the same machine (Intel Core
i5-12400F, 12 threads, Linux 7.0) with `connbench`, which sends `GET /` and
checks each answer: 64 keep-alive clients for 200,000 requests, then a new
connection for each request with 64 clients and with one. `oneconn` runs
under `systemd-socket-activate --inetd -a`, `server/` in its threads mode.
Three rounds, the two servers one after the other in each; the machine was
running other work (load average 3 to 6).

| Clients | `server/` threads | `oneconn` | |
|---|---|---|---|
| 64, keep-alive | 447,000 to 771,000 req/s, p50 70 to 91 µs | 589,000 to 826,000 req/s, p50 54 to 74 µs | about the same, with less work per request |
| 64, a connection per request | 16,800 to 19,800 req/s | 8,000 to 14,700 req/s | 0.5 to 0.75 times |
| 1, a connection per request | 17,000 to 31,100 req/s, p50 27 to 38 µs | 1,070 to 1,850 req/s, p50 0.26 to 1.04 ms | 10 to 30 times slower |

No answer was wrong in either. Once a connection is open, the proven
program is as fast as the threads mode: both spend their time in the
kernel's `read` and `write`. Opening a connection costs it a `fork` and an
`exec`, about 0.5 to 1 ms, where `server/` starts a thread. With 64 clients
those overlap on 12 cores; with one, nothing hides them. Under systemd
proper, which makes a unit for each connection, a connection would cost
more than under `systemd-socket-activate`.

So the design suits keep-alive clients, such as a proxy in front that keeps
its connections open, and not clients that open one connection for each
request. Raw data: [`benchmarks/2026-12-22-oneconn/`](benchmarks/2026-12-22-oneconn/),
with `strace` of one run: the runtime's start (`sysinfo`, `getrlimit`,
`rt_sigprocmask`, `rt_sigaction`), the program's `read` and `write`, and
`exit_group`.

**With routing and the connection machine.** The same day, `oneconn`
gained `router::dispatch` (three routes, a checked `:id`), the `lifecycle`
state machine (keep-alive by RFC 9112, at most 1,000 requests, 413 and 400
refusals) and constant answers for 200, 400, 404 and 405. All of it was
proven by the build's tactic, with no new proof by hand; a slice one byte
past the head, planted in `closes`, was rejected. Same script, again three
rounds, the machine busier (load average 24):

| Clients | `server/` threads | `oneconn` |
|---|---|---|
| 64, keep-alive | 461,000 to 647,000 req/s | 509,000 to 830,000 req/s |
| 64, a connection per request | 19,500 to 19,600 req/s | 13,500 to 15,000 req/s |
| 1, a connection per request | 29,500 to 31,500 req/s | 1,170 to 1,600 req/s |

Routing and the machine cost nothing that shows: the keep-alive numbers are
those of the fixed answer. Raw data:
[`benchmarks/2026-12-22-oneconn-routing/`](benchmarks/2026-12-22-oneconn-routing/).
(A first try of this run hit another service that had taken the port meant
for `oneconn`; the script now refuses to start when a port is taken.)

**With time limits.** Later that day, `oneconn` gained its own time
limits: a `poll` on descriptor 0 before each read, and a reading of the
monotonic clock while a request is partly read. Same script, three rounds,
load average about 6:

| Clients | `server/` threads | `oneconn` |
|---|---|---|
| 64, keep-alive | 617,000 to 769,000 req/s | 610,000 to 759,000 req/s |
| 64, a connection per request | 18,300 to 19,700 req/s | 14,300 to 14,800 req/s |
| 1, a connection per request | 28,900 to 29,700 req/s | 1,180 to 3,050 req/s |

The `poll` before each read does not show next to the spread between
rounds. Raw data:
[`benchmarks/2026-12-22-oneconn-timeouts/`](benchmarks/2026-12-22-oneconn-timeouts/).

### Caveats

- In the first run, `oneconn` did not route and its answer was fixed. In
  the second, its answers are constants, where `server/` writes each one
  with the proven response writers: the numbers compare the cost of the two
  ways of running more than two equal servers.
- `systemd-socket-activate` is a test tool. Under systemd, or behind
  `inetd`, the cost of a connection differs.
- The spread between rounds is wide because the machine was not idle.

## 2026-12-23, HTTPS in `ironwire-web`

What the feature `tls` costs next to plain HTTP, with the page of the example `demo` (TLS 1.3,
a P-256 certificate, rustls 0.23.49 with aws-lc-rs). `scripts/bench-tls.sh`; an i5-12400F with
12 threads, of which client and server together could use 6. Averages of 3 rounds; all of them
are in [`benchmarks/2026-12-23-tls/`](benchmarks/2026-12-23-tls/).

| | HTTP | HTTPS |
|---|---|---|
| a request on an open connection, 64 connections: processor time of the server | 37 µs | 46 µs |
| the same, requests per second | 101,000 | 76,000 |
| a new connection with one request, a light client: processor time of the server | 54 µs | 272 µs |
| the same, connections per second | 17,300 | 3,600 |
| a new connection with one request, client and server at full load: processor time | 178 µs | 1,508 µs |
| the same, connections per second | 14,300 | 1,130 |
| memory of a connection that waits | 14 KiB | 22 KiB |

- **On open connections, HTTPS costs about a quarter more processor time.** A new connection
  costs five times as much or more, so clients should keep theirs open.
- **The last cost of a new connection was that of the limit, not of the handshake.** The 6 threads
  were a CPU quota of the container (`--cpus 6`). When client and server use it up, Linux stops them
  for a part of each tenth of a second, and this processor then runs at 800 MHz instead of 4,000:
  everything takes several times the processor time, plain HTTP too.
  [Measured apart](#2026-12-23-what-a-new-https-connection-costs-under-a-cpu-quota), it is 310 to
  350 µs at full load.
- Client and server share the machine, and the client does a handshake too: requests per second
  say what both can do together. The machine runs other services, and rounds differ by up to 18%.
- Each handshake is a whole one: the client does not resume sessions, which browsers do.
- No proxy was measured, so this does not say whether Caddy costs more or less.

## 2026-12-23, what a new HTTPS connection costs under a CPU quota

Why did a new connection cost 1.5 ms [above](#2026-12-23-https-in-ironwire-web)? The same programs,
32 connections at a time, 10,000 or 20,000 in all, client and server in one container of an
i5-12400F (6 cores, 12 threads, `intel_pstate` with `powersave`), Linux 7.0:

| Limit of the container | user | system | together | clock, middle of the samples |
|---|---|---|---|---|
| none | 274 to 305 µs | 33 to 41 µs | 309 to 346 µs | 4,000 MHz |
| 6 threads of 3 cores (`--cpuset-cpus 0-5`) | 288 to 317 µs | 30 to 39 µs | 318 to 351 µs | 4,000 MHz |
| a quota of 6 (`--cpus 6`) that is not used up | 295 to 302 µs | 34 to 39 µs | 332 to 337 µs | 4,000 MHz |
| **the same, used up** | 727 to 1,297 µs | 83 to 136 µs | **810 to 1,433 µs** | **800 MHz** |

- **It is not a lock, and not the handshake.** User and system time grow by the same factor, there are
  as many context switches, and plain HTTP goes from 38 to 146 µs in the same way.
- Whether the quota is used up is chance: other work on the machine keeps the two below it. The clock
  was sampled in one run of the last line, and in eight of the others.
- **If a limit of a container is there to be reached, give it cores (`--cpuset-cpus`) and no quota**, or
  a quota with room. A loop that only counts did not get slower under the same quota, so this is about
  programs that wait and wake up, on this processor with this setting. Others were not tried.

## 2026-12-23, HTTP/2 in `ironwire-web`

What the feature `http2` costs next to HTTP/1.1, both over TLS 1.3, with the example `demo`
(`h2` 0.4.21). `scripts/bench-http2.sh`; an i5-12400F with 12 threads for client and server
together. Averages of 3 rounds; all of them are in
[`benchmarks/2026-12-23-http2/`](benchmarks/2026-12-23-http2/).

| | HTTP/1.1 | HTTP/2 |
|---|---|---|
| a request, 64 connections with one at a time: processor time of the server | 12.5 µs | 19.2 µs |
| the same, requests per second | 285,000 | 191,000 |
| 4 connections with 16 at a time | | 19.4 µs, 191,000 per second |
| 64 connections with 16 at a time | | 18.3 µs, 293,000 per second |
| 100 KB there and back, 16 at a time: 16 connections | 138 µs | 230 µs |
| the same over one connection | | 215 µs |
| a new connection with one request | 355 µs | 388 µs |
| memory of a connection that waits | 25 KiB | 37 KiB |
| memory of a connection with 99 bodies of 1 KB that do not end | | 538 KiB |

- **HTTP/2 costs the server about half as much again for each request**, for short ones and for
  long ones. It is not there for speed on the server: a browser gets by with one connection,
  and so with one handshake.
- One connection is the work of one task, so a long body over a single one is slower than over
  several: 5,400 per second against 14,800.
- The machine runs other services, and was much less busy in the first round than in the others:
  requests per second differ by up to a factor of 2.4 between rounds, and processor time by up to
  30%. Do not compare with the table above, which was measured with half of the processor.
- Client and server share the machine. No network lies between them, where HTTP/2 can win or lose
  the most.

## 2026-12-23, HTTP/3 in `ironwire-web`

What the experimental feature `http3` costs next to the others, all over TLS 1.3, with the example
`demo` (`quinn` 0.11.12, `h3` 0.0.9). `scripts/bench-http2.sh`; an i5-12400F with 12 threads for
client and server together. Averages of 3 rounds, which differ by up to 7% in processor time; all of
them are in [`benchmarks/2026-12-23-http3/`](benchmarks/2026-12-23-http3/).

| Processor time of the server | HTTP/1.1 | HTTP/2 | HTTP/3 |
|---|---|---|---|
| a request, 64 connections with one at a time | 14.3 µs | 20.6 µs | 34.8 µs |
| 4 connections with 16 at a time | | 20.8 µs | 36.1 µs |
| 64 connections with 16 at a time | | 17.2 µs | 34.4 µs |
| 100 KB there and back, 16 at a time: 16 connections | 124 µs | 217 µs | 453 µs |
| the same over one connection | | 203 µs | 908 µs |
| a new connection with one request | 330 µs | 374 µs | 875 µs |
| memory of a connection that waits | 25 KiB | 37 KiB | 55 KiB |

- **HTTP/3 is not there for speed on the server.** What the system does for TCP, such as putting
  packets in order and sending the lost ones again, the program does itself for QUIC.
- **64 KiB of a body may be on the way**, as over HTTP/2, so a long upload over a slow network with a
  long way is slower than what the network could do.
- One answer more is in the cost of a new connection: the question whether the client is at its
  address.
- The clients differ, so requests per second say more about them. Client and server share the
  machine: there is no loss of packets here, for which HTTP/3 is made.

## The same CRUD service in Ironwire, Go, Node, Spring and Python

One small service over PostgreSQL ([`bench/crud/SPEC.md`](../bench/crud/SPEC.md):
read, list, create, update, delete, with validation), written the ordinary
way in five stacks. The Ironwire one is
[`framework/examples/bench-crud`](../framework/examples/bench-crud) at commit
`74eee49`: the proven HTTP core called from unproven Rust (Tokio, SQLx,
`serde_json`).

Method: `bench/crud/run.py bench`. Each application is one process alone on
one CPU core, with 10 database connections; PostgreSQL has two other cores
and the load generator (`wrk`, 64 keep-alive connections) the fourth. Every
application first passes the 6,557 checks of `check.py`. Each scenario is
loaded until its rate stops growing, then measured for 15 s; the numbers are
medians of 3 rounds, each on a freshly started application and a table of
10,000 rows. Raw output, with the lowest and highest rounds:
[`benchmarks/2026-12-22-crud-2/`](benchmarks/2026-12-22-crud-2/).

Requests per second on one core, once warm:

| Scenario | Ironwire | Go | Node (Fastify) | Spring Boot | Python (FastAPI) |
|---|---|---|---|---|---|
| `GET /health`, no database | 77,846 | 39,757 | 33,447 | 30,113 | 8,562 |
| read one item | 19,498 | 19,458 | 15,409 | 12,230 | 3,540 |
| list 20 items | 12,779 | 12,304 | 9,476 | 9,059 | 2,652 |
| update | 18,711 | 17,468 | 11,793 | 9,663 | 2,808 |
| create | 19,767 | 18,579 | 12,587 | 10,029 | 2,835 |

Latency, start and memory:

| | Ironwire | Go | Node (Fastify) | Spring Boot | Python (FastAPI) |
|---|---|---|---|---|---|
| read, at full load: p50 / p99 | 3.3 / 5.2 ms | 3.1 / 6.6 ms | 3.9 / 7.1 ms | 3.5 / 30.1 ms | 18.4 / 30.5 ms |
| read, at 1,000 requests/s: p50 / p99 | 0.56 / 1.21 ms | 0.51 / 1.05 ms | 0.58 / 1.64 ms | 0.67 / 3.15 ms | 1.04 / 2.64 ms |
| start to first item served | 22 ms | 33 ms | 0.29 s | 6.8 s | 0.37 s |
| memory at rest / after load | 6 / 8 MiB | 12 / 19 MiB | 68 / 104 MiB | 213 / 285 MiB | 53 / 55 MiB |

No request failed. How to read this:

- **Ironwire and Go are level with a database.** Reads are equal; Ironwire is
  4% ahead on lists, 7% on updates and 6% on creates. It led every round of
  updates and creates, but these gaps are smaller than its own spread between
  rounds (10% to 17%). Without the database, Ironwire answers twice as many requests as
  Go.
- **What changed.** In the run before,
  [`benchmarks/2026-12-22-crud/`](benchmarks/2026-12-22-crud/) (Ironwire at
  `4138487`), Go was 18% to 26% ahead in every database scenario. A profile
  showed that SQLx's pool made one more round trip to PostgreSQL per request
  than Go did, and [a change in
  `ironwire-data`](#2026-12-22-ironwire-data-one-round-trip-per-statement)
  removed it. The two runs cannot be compared number by number: the machine
  was slower this time, and Go's read rate, with the same program, is 15% lower.
- **Only plain SQL gains.** The benchmark runs single statements on
  `&Database`. An application that uses SeaORM, `Repository` or
  transactions still makes the second round trip, and we did not measure one
  here.
- **This does not measure the proofs.** Most of the work of a request here
  is unproven Rust, and there is no plain Rust service to compare with, so
  the result cannot be credited to, or held against, the proven core.
- **Small differences mean little.** Rounds of one application differ by up
  to 71% (Node's creates) on a shared virtual machine; Ironwire's and Go's by
  up to 30%.
- **Spring needs time.** In its first 10 s of reads it served about 2,400
  requests per second, a fifth of its warm rate, and took 90 to 120 s to get
  there, after the `/health` load. With one core, the compiler and the
  application share it; more cores would shorten this and the start.
- The application's core was full in every full-load scenario.
  PostgreSQL's two cores were at most 72% busy (Ironwire's updates) and the
  generator's at most 77% (Ironwire's `/health`), so those two numbers may be
  a little low. With slower queries, the gaps shrink.
- `wrk` sends the next request only after an answer, so latency at full load
  mostly shows the queue; the fixed-rate line is the one to compare.
- `synchronous_commit` is off, so writes do not measure the disk. The
  numbers of `server/`, `ironwire-web` and `ironwire-data` above come from
  other machines and cannot be compared with these.
- An earlier run without Ironwire is in
  [`benchmarks/2026-12-21-crud/`](benchmarks/2026-12-21-crud/).

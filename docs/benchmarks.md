# Benchmarks

Measured with `scripts/bench.sh` (`line`, `head` or `chunked` mode). Raw numbers, one line per round, are in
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

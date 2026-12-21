# Benchmarks

Measured with `scripts/bench.sh`. Raw numbers, one line per round, are in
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

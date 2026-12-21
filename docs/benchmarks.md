# Benchmarks

> No results yet.

## Method (planned)

- Same input corpus (`corpus/`) for Rattle and for the comparison
  implementation.
- Same machine, with CPU model, kernel and compiler versions recorded.
- Metrics: throughput in MB/s, median and 99th percentile latency per line.
- Baseline: Rust [httparse](https://github.com/seanmonstar/httparse).
- Every number comes from a versioned script (`scripts/bench.sh`). Raw
  numbers are published alongside any summary, including results where
  Rattle is slower.

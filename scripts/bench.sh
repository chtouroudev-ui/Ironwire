#!/bin/bash
# Benchmarks the Rattle parsers (O3) against httparse (Rust) on the same
# bytes.
#   line: parse_request_line on every file of corpus/valid and
#         corpus/invalid, each followed by an empty header block.
#   head: parse_head on every file of corpus/heads, as they are.
#   chunked: parse_chunked on every file of corpus/chunked, against a loop
#         over httparse::parse_chunk_size.
#   route: router::dispatch on corpus/routes, against matchit.
#
# Usage, from the repository root: scripts/bench.sh [ROUNDS] [line|head|chunked|route]
# Needs bazel (with user.bazelrc set up), cargo, and awk. Writes the raw
# round times to bench/results/ and prints a summary.

set -euo pipefail
rounds=${1:-20000}
mode=${2:-line}
out=bench/results/$mode
mkdir -p "$out"
inputs=$(mktemp -d)
trap 'rm -rf "$inputs"' EXIT

if [ "$mode" = route ]; then
  cp corpus/routes/table.txt "$inputs/table.txt"
  cp corpus/routes/requests.txt "$inputs/requests.txt"
elif [ "$mode" = chunked ]; then
  for f in corpus/chunked/*.bin; do
    cp "$f" "$inputs/$(echo "$f" | tr / _)"
  done
elif [ "$mode" = head ]; then
  for f in corpus/heads/valid/*.bin corpus/heads/invalid/*.bin; do
    cp "$f" "$inputs/$(echo "$f" | tr / _)"
  done
else
  for f in corpus/valid/*.bin corpus/invalid/*.bin; do
    { cat "$f"; printf '\r\n'; } > "$inputs/$(echo "$f" | tr / _)"
  done
fi
if [ "$mode" = route ]; then
  files=("$inputs/table.txt" "$inputs/requests.txt")
  count=$(wc -l < "$inputs/requests.txt")
  bytes=$(wc -c < "$inputs/requests.txt")
else
  files=("$inputs"/*)
  count=${#files[@]}
  bytes=$(cat "${files[@]}" | wc -c)
fi

bazel build -c opt //bench/rattle:bench >&2
rattle=$(bazel cquery -c opt --output=files //bench/rattle:bench 2>/dev/null | head -1)
(cd bench/rust && cargo build --release --locked -q) >&2
rust=bench/rust/target/release/httparse-bench

{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //')"
  echo "kernel: $(uname -r)"
  echo "rustc: $(cd bench/rust && rustc --version)"
  echo "rattle: $(git -C "$(bazel info output_base 2>/dev/null)/external/rattle+" rev-parse HEAD 2>/dev/null || echo see MODULE.bazel)"
  echo "mode: $mode"
  echo "inputs: $count inputs, $bytes bytes per round, $rounds rounds"
} > "$out/machine.txt"

"$rattle" "$rounds" "$mode" "${files[@]}" > "$out/rattle.txt"
rustname=httparse
[ "$mode" = route ] && rustname=matchit
"$rust" "$rounds" "$mode" "${files[@]}" > "$out/$rustname.txt"

summary() {
  grep -v checksum "$2" | sort -n | awk -v name="$1" -v bytes="$bytes" -v lines="$count" '
    { t[NR] = $1 }
    END {
      median = t[int((NR + 1) / 2)]; p99 = t[int(NR * 0.99)]
      printf "%-9s median %8.1f ns/input  p99 %8.1f ns/input  %8.1f MB/s (at the median)\n",
        name, median / lines, p99 / lines, bytes / median * 1000
    }'
}
cat "$out/machine.txt"
summary rattle "$out/rattle.txt"
summary "$rustname" "$out/$rustname.txt"

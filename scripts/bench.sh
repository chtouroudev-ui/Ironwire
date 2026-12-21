#!/bin/bash
# Benchmarks parse_request_line (Rattle, O3) against httparse (Rust) on the
# same bytes: every file of corpus/, each followed by an empty header block.
#
# Usage, from the repository root: scripts/bench.sh [ROUNDS]
# Needs bazel (with user.bazelrc set up), cargo, and awk. Writes the raw
# round times to bench/results/ and prints a summary.

set -euo pipefail
rounds=${1:-20000}
out=bench/results
mkdir -p "$out"
inputs=$(mktemp -d)
trap 'rm -rf "$inputs"' EXIT

for f in corpus/valid/*.bin corpus/invalid/*.bin; do
  name=$(echo "$f" | tr / _)
  { cat "$f"; printf '\r\n'; } > "$inputs/$name"
done
files=("$inputs"/*)
bytes=$(cat "${files[@]}" | wc -c)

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
  echo "inputs: ${#files[@]} files, $bytes bytes per round, $rounds rounds"
} > "$out/machine.txt"

"$rattle" "$rounds" "${files[@]}" > "$out/rattle.txt"
"$rust" "$rounds" "${files[@]}" > "$out/httparse.txt"

summary() {
  grep -v checksum "$2" | sort -n | awk -v name="$1" -v bytes="$bytes" -v lines="${#files[@]}" '
    { t[NR] = $1 }
    END {
      median = t[int((NR + 1) / 2)]; p99 = t[int(NR * 0.99)]
      printf "%-9s median %8.1f ns/line  p99 %8.1f ns/line  %8.1f MB/s (at the median)\n",
        name, median / lines, p99 / lines, bytes / median * 1000
    }'
}
cat "$out/machine.txt"
summary rattle "$out/rattle.txt"
summary httparse "$out/httparse.txt"

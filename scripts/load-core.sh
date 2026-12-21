#!/bin/bash
# Checks libironwire_core.so inside a multi-threaded Tokio server on
# 127.0.0.1 (framework/ironwire-core/examples/server.rs), with every answer
# compared with corpus/heads/expected.tsv: keep-alive clients, then abusive
# ones, several times over. Prints the server's memory after each run.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/load-core.sh [CONNECTIONS] [REQUESTS] [PASSES]
# Needs cargo, no bazel. Writes the output to bench/results/load-core/ and
# exits with status 1 if an answer was wrong or the server ended.

set -euo pipefail
connections=${1:-64}
requests=${2:-100000}
passes=${3:-4}
address=127.0.0.1:18081
out=bench/results/load-core
mkdir -p "$out"

(cd framework && cargo build --release --locked -q --examples) >&2
examples=framework/target/release/examples

"$examples/server" "$address" &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
sleep 1

memory() {
  kill -0 "$pid"
  echo "server: $(awk '/VmHWM|VmRSS|Threads/ {printf "%s %s %s  ", $1, $2, $3}' "/proc/$pid/status")mappings: $(wc -l < "/proc/$pid/maps")"
}

{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //')"
  echo "kernel: $(uname -r)"
  echo "library: $(sha256sum framework/core-lib/libironwire_core.so | cut -c1-16)"
  memory
  for pass in $(seq "$passes"); do
    echo "pass $pass"
    "$examples/load" "$address" normal "$connections" "$requests"
    memory
    "$examples/load" "$address" abuse "$connections" 1000
    memory
  done
  sleep 2
  memory
  echo "the server still runs, and every answer was right"
} 2>&1 | tee "$out/summary.txt"

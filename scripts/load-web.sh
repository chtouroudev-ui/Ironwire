#!/bin/bash
# Checks ironwire-web under load on 127.0.0.1: its demo application
# (framework/ironwire-web/examples/demo.rs) gets keep-alive clients, abusive
# ones, then both at once, several times over, and the status and body of every
# answer is checked. Prints the server's memory after each run, then stops the
# server under load to see that it stops well.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/load-web.sh [CONNECTIONS] [REQUESTS] [PASSES]
# Needs cargo, no bazel. Writes the output to bench/results/load-web/ and
# exits with status 1 if an answer was wrong or the server ended.

set -euo pipefail
connections=${1:-64}
requests=${2:-20000}
passes=${3:-3}
address=127.0.0.1:18082
out=bench/results/load-web
mkdir -p "$out"

(cd framework && cargo build --release --locked -q -p ironwire-web --examples) >&2
examples=framework/target/release/examples
export LD_LIBRARY_PATH=framework/core-lib

PORT=${address#*:} ACCESS_LOG=false "$examples/demo" 2> "$out/server.log" &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
sleep 1

memory() {
  kill -0 "$pid"
  echo "server: $(awk '/VmHWM|VmRSS|Threads/ {printf "%s %s %s  ", $1, $2, $3}' "/proc/$pid/status")files: $(ls "/proc/$pid/fd" | wc -l)"
}

{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //')"
  echo "kernel: $(uname -r)"
  echo "library: $(sha256sum framework/core-lib/libironwire_core.so | cut -c1-16)"
  memory
  for pass in $(seq "$passes"); do
    echo "pass $pass"
    "$examples/load_web" "$address" normal "$connections" "$requests"
    memory
    "$examples/load_web" "$address" abuse "$connections" 1000
    memory
    "$examples/load_web" "$address" abuse "$connections" 1000 &
    abuse=$!
    "$examples/load_web" "$address" normal "$connections" "$requests"
    wait "$abuse"
    memory
  done
  sleep 2
  memory
  # Stop it while clients wait for their next request.
  "$examples/load_web" "$address" normal "$connections" 1000000 > /dev/null 2>&1 &
  sleep 1
  start=$(date +%s%N)
  kill -TERM "$pid"
  while kill -0 "$pid" 2>/dev/null; do sleep 0.01; done
  echo "stopped under load after $((($(date +%s%N) - start) / 1000000)) ms"
  if grep -E "ERROR|panicked" "$out/server.log"; then exit 1; fi
  echo "every answer was right, and the server logged no error"
} 2>&1 | tee "$out/summary.txt"

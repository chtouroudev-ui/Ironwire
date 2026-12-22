#!/bin/bash
# Runs the HTTP/1.1 conformance checks and the mutation fuzzer of bench/rust,
# which were written for the experimental server (server/), against the demo of
# ironwire-web (framework/ironwire-web/examples/demo.rs).
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/conform-web.sh [FUZZ_CASES] [FUZZ_THREADS] [SEED]
# Needs cargo, no bazel. Writes the output to bench/results/conform-web/ and
# exits with status 1 if a MUST is not met, a fuzz check failed, or the server
# ended or logged an error.

set -euo pipefail
cases=${1:-100000}
threads=${2:-16}
seed=${3:-11400714819323198485}
address=127.0.0.1:18084
out=bench/results/conform-web
mkdir -p "$out"

(cd bench/rust && cargo build --release --locked -q) >&2
(cd framework && cargo build --release --locked -q -p ironwire-web --examples) >&2
export LD_LIBRARY_PATH=framework/core-lib

PORT=${address#*:} ACCESS_LOG=false framework/target/release/examples/demo 2> "$out/server.log" &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
sleep 1

{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "library: $(sha256sum framework/core-lib/libironwire_core.so | cut -c1-16)"
  bench/rust/target/release/conform "$address"
  echo "fuzz: seed $seed"
  bench/rust/target/release/fuzz "$address" "$cases" "$threads" "$seed"
  kill -0 "$pid"
  echo "server: $(awk '/VmHWM|VmRSS|Threads/ {printf "%s %s %s  ", $1, $2, $3}' "/proc/$pid/status")"
  if grep -E "ERROR|panicked" "$out/server.log"; then exit 1; fi
  echo "the server logged no error"
} 2>&1 | tee "$out/summary.txt"

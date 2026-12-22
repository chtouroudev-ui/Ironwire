#!/bin/bash
# Runs the mutation fuzzer of bench/rust/src/bin/fuzz.rs against the
# experimental server (server/), started here in one mode.
#
# Usage, from the repository root:
#   scripts/fuzz.sh [CASES] [THREADS] [threads | epoll WORKERS] [SEED]
# Needs bazel (with user.bazelrc set up) and cargo. Writes the output to
# bench/results/fuzz-<mode>/summary.txt and exits with status 1 if a check
# failed or the server died.

set -euo pipefail
cases=${1:-100000}
threads=${2:-16}
mode=${3:-threads}
workers=${4:-4}
seed=${5:-11400714819323198485}
address=127.0.0.1:18081
out=bench/results/fuzz-$mode
mkdir -p "$out"

bazel build -c opt //server >&2
server=$(bazel cquery -c opt --output=files //server 2>/dev/null | head -1)
(cd bench/rust && cargo build --release --locked -q) >&2

if [ "$mode" = epoll ]; then
  "$server" "$address" epoll "$workers" > /dev/null &
else
  "$server" "$address" threads > /dev/null &
fi
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
sleep 1

status=0
{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "server mode: $mode$([ "$mode" = epoll ] && echo ", $workers workers"), seed $seed"
  bench/rust/target/release/fuzz "$address" "$cases" "$threads" "$seed" || status=1
  if kill -0 $pid 2>/dev/null; then
    echo "server RSS after: $(awk '/VmRSS/ {print $2, $3}' /proc/$pid/status), threads: $(awk '/Threads/ {print $2}' /proc/$pid/status)"
  else
    echo "server died"
    status=1
  fi
} | tee "$out/summary.txt"
exit $status

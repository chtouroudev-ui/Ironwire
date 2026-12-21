#!/bin/bash
# Checks that the experimental server (server/) stays up and answers right
# under local load: keep-alive clients with checked answers, then abusive
# clients (garbage, cut requests, smuggling attempts, oversized heads), then
# keep-alive clients again. Prints the server's memory (RSS) between runs.
#
# Usage, from the repository root:
#   scripts/load.sh [CONNECTIONS] [REQUESTS] [threads | epoll WORKERS]
# Needs bazel (with user.bazelrc set up) and cargo. Writes the output to
# bench/results/load/ and exits with status 1 if a run failed.

set -euo pipefail
connections=${1:-64}
requests=${2:-20000}
mode=${3:-threads}
workers=${4:-4}
address=127.0.0.1:18080
out=bench/results/load-$mode
mkdir -p "$out"

bazel build -c opt //server >&2
server=$(bazel cquery -c opt --output=files //server 2>/dev/null | head -1)
(cd bench/rust && cargo build --release --locked -q) >&2
load=bench/rust/target/release/load

if [ "$mode" = epoll ]; then
  "$server" "$address" epoll "$workers" > /dev/null &
else
  "$server" "$address" threads > /dev/null &
fi
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
sleep 1
rss() { echo "server RSS: $(awk '/VmRSS/ {print $2, $3}' /proc/$pid/status), threads: $(awk '/Threads/ {print $2}' /proc/$pid/status)"; }

{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //')"
  echo "kernel: $(uname -r)"
  echo "server mode: $mode$([ "$mode" = epoll ] && echo ", $workers workers")"
  rss
  "$load" "$address" normal "$connections" "$requests"
  rss
  "$load" "$address" abuse "$connections" 200
  rss
  "$load" "$address" normal "$connections" "$requests"
  sleep 2
  rss
} 2>&1 | tee "$out/summary.txt"

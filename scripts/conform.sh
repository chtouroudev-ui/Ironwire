#!/bin/bash
# Runs the HTTP/1.1 conformance checks of bench/rust/src/bin/conform.rs
# against the experimental server (server/), in both modes.
#
# Usage, from the repository root:
#   scripts/conform.sh
# Needs bazel (with user.bazelrc set up) and cargo. Writes the output to
# bench/results/conform/summary.txt and exits with status 1 if a MUST is
# not met in either mode.

set -euo pipefail
address=127.0.0.1:18082
out=bench/results/conform
mkdir -p "$out"

bazel build -c opt //server >&2
server=$(bazel cquery -c opt --output=files //server 2>/dev/null | head -1)
(cd bench/rust && cargo build --release --locked -q) >&2

status=0
{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  for mode in threads epoll; do
    if [ "$mode" = epoll ]; then
      "$server" "$address" epoll 2 > /dev/null 2>&1 &
    else
      "$server" "$address" threads > /dev/null 2>&1 &
    fi
    pid=$!
    sleep 1
    echo "== server mode: $mode"
    bench/rust/target/release/conform "$address" || status=1
    kill $pid
    wait $pid 2>/dev/null || true
  done
} | tee "$out/summary.txt"
exit $status

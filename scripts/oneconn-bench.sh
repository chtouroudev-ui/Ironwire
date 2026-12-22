#!/bin/bash
# Compares oneconn (one proven process per connection, started by
# systemd-socket-activate) with server/'s threads mode, on the same machine:
# keep-alive clients, then a new connection for each request.
#
# Usage, from the repository root, on a host with systemd-socket-activate:
#   scripts/oneconn-bench.sh [ROUNDS]
# Needs bazel (with user.bazelrc set up) and cargo. Writes the output to
# bench/results/oneconn/.

set -euo pipefail
rounds=${1:-3}
out=bench/results/oneconn
mkdir -p "$out"

bazel build -c opt //server //oneconn >&2
server=$(bazel cquery -c opt --output=files //server 2>/dev/null | head -1)
oneconn=$(bazel cquery -c opt --output=files //oneconn 2>/dev/null | head -1)
(cd bench/rust && cargo build --release --locked -q) >&2
bench=bench/rust/target/release/connbench

for port in 18080 18190; do
  if ss -ltn | grep -q ":$port "; then echo "port $port is taken" >&2; exit 1; fi
done

"$server" 127.0.0.1:18080 threads > /dev/null 2>&1 &
threads=$!
systemd-socket-activate -l 127.0.0.1:18190 --inetd -a "$oneconn" > /dev/null 2>&1 &
activate=$!
trap 'kill $threads $activate 2>/dev/null || true' EXIT
sleep 1

{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //'), $(nproc) threads"
  echo "kernel: $(uname -r)"
  echo "load before: $(cut -d' ' -f1-3 /proc/loadavg)"
  for round in $(seq "$rounds"); do
    for run in "keepalive 64 200000" "fresh 64 20000" "fresh 1 5000"; do
      set -- $run
      echo "threads $("$bench" 127.0.0.1:18080 "$1" "$2" "$3")"
      echo "oneconn $("$bench" 127.0.0.1:18190 "$1" "$2" "$3")"
    done
  done
  echo "load after: $(cut -d' ' -f1-3 /proc/loadavg)"
} | tee "$out/run.txt"

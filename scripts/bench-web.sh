#!/bin/bash
# Compares ironwire-web with the experimental server (server/) on the same
# routes: the load generator of bench/rust, on the same machine, against each
# in turn, several rounds. Prints requests per second, latency, CPU time per
# request, and memory at rest and at its highest.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/bench-web.sh [ROUNDS] [REQUESTS_PER_RUN]
# Needs bazel (with user.bazelrc set up) and cargo, and a quiet machine.
# Writes the output to bench/results/bench-web/.

set -euo pipefail
rounds=${1:-3}
total=${2:-6400000}
port=18083
address=127.0.0.1:$port
out=bench/results/bench-web
mkdir -p "$out"

bazel build -c opt //server >&2
server=$(realpath "$(bazel cquery -c opt --output=files //server 2>/dev/null | head -1)")
(cd bench/rust && cargo build --release --locked -q) >&2
(cd framework && cargo build --release --locked -q -p ironwire-web --examples) >&2
load=bench/rust/target/release/load
export LD_LIBRARY_PATH=framework/core-lib

pid=
trap '[ -z "$pid" ] || kill $pid 2>/dev/null || true' EXIT

start() {
  case $1 in
    threads) "$server" "$address" threads > /dev/null 2>&1 & ;;
    epoll-*) "$server" "$address" epoll "${1#epoll-}" > /dev/null 2>&1 & ;;
    ironwire-web) PORT=$port ACCESS_LOG=false framework/target/release/examples/demo > /dev/null 2>&1 & ;;
  esac
  pid=$!
  sleep 1
}

kib() { awk -v key="$1:" '$1 == key {print $2}' "/proc/$pid/status"; }
# User and system time so far, in ticks of 10 ms.
ticks() { awk '{print $14 + $15}' "/proc/$pid/stat"; }

{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "commit: $(git describe --always --dirty)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //')"
  echo "kernel: $(uname -r)"
  echo "load average before: $(cut -d' ' -f1-3 /proc/loadavg)"
  echo "server,connections,round,requests/s,p50 us,p99 us,max us,wrong,cpu us/request,KiB at rest,KiB at most"
  for connections in 64 512; do
    for round in $(seq "$rounds"); do
      for name in threads epoll-4 epoll-12 ironwire-web; do
        start "$name"
        rest=$(kib VmRSS)
        before=$(ticks)
        line=$("$load" "$address" normal "$connections" $((total / connections)) | grep ^normal)
        cpu=$(echo "$(ticks) $before $total" | awk '{printf "%.2f", ($1 - $2) * 10000 / $3}')
        numbers=$(sed -E 's|.*: [0-9]+ answered right, ([0-9]+) wrong, .* s, ([0-9]+) requests/s, latency p50 ([0-9.]+) us, p99 ([0-9.]+) us, max ([0-9.]+) us|\2,\3,\4,\5,\1|' <<< "$line")
        echo "$name,$connections,$round,$numbers,$cpu,$rest,$(kib VmHWM)"
        kill "$pid"
        wait "$pid" 2>/dev/null || true
        pid=
        sleep 1
      done
    done
  done
} 2>&1 | tee "$out/summary.csv"

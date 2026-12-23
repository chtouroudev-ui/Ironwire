#!/bin/bash
# What HTTP/2 and HTTP/3 cost next to HTTP/1.1 in `ironwire-web`, all with encryption: requests on
# connections that stay open, long bodies, new connections, and memory. Client and server share the
# machine, so CPU time of the server says more than requests per second.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/bench-http2.sh [ROUNDS] [FOLDER_OF_THE_EXAMPLES]
# Needs a quiet machine, and cargo unless the examples are built (with the feature `http3`).
# Everything is on 127.0.0.1. Writes to bench/results/bench-http2/.

set -euo pipefail
ulimit -n 8192
rounds=${1:-3}
examples=${2:-}
port=18100
out=bench/results/bench-http2
mkdir -p "$out"
if [ -z "$examples" ]; then
  (cd framework && cargo build --release --locked -q -p ironwire-web --features http3 --examples) >&2
  examples=framework/target/release/examples
fi
export LD_LIBRARY_PATH=framework/core-lib

folder=$(mktemp -d)
trap 'rm -rf "$folder"' EXIT
"$examples/load_tls" certificate "$folder"

start() {
  # Ports of closed connections wait a minute, so each server has a port of its own.
  port=$((port + 1))
  env PORT=$port HTTP3=true ACCESS_LOG=false MAX_CONNECTIONS_PER_ADDRESS=0 MAX_CONNECTIONS=20000 \
    TLS_CERT_FILE="$folder/cert" TLS_KEY_FILE="$folder/key" "$examples/demo" > "$folder/log" 2>&1 &
  pid=$!
  sleep 0.5
  kill -0 "$pid" || { cat "$folder/log"; exit 1; }
}
stop() { kill "$pid"; wait "$pid" 2>/dev/null || true; pid=; }
# HTTP/3 has a client of its own.
load() { if [ "$1" = h3 ]; then "$examples/load_http3" "$@"; else "$examples/load_tls" "$@"; fi; }
# User and system time so far, in ticks of 10 ms.
ticks() { awk '{print $14 + $15}' "/proc/$pid/stat"; }
kib() { awk -v name="$1:" '$1 == name {print $2}' "/proc/$pid/status"; }

{
  # Here, since this part is a shell of its own.
  pid=
  trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null || true' EXIT
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "commit: $(git describe --always --dirty)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //'), $(nproc) threads"
  echo "kernel: $(uname -r)"
  echo "load average before: $(cut -d' ' -f1-3 /proc/loadavg)"
  echo "protocol,what,connections,streams of each,round,requests/s,server cpu us/request,most memory MiB"
  for round in $(seq "$rounds"); do
    for what in "https keep 64 1 600000" "h2 keep 64 1 600000" "h2 keep 4 16 600000" "h2 keep 64 16 600000" \
      "h3 keep 64 1 200000" "h3 keep 4 16 200000" "h3 keep 64 16 200000" \
      "https echo 16 1 20000" "h2 echo 16 1 20000" "h2 echo 1 16 20000" "h3 echo 16 1 5000" "h3 echo 1 16 5000" \
      "https new 32 1 10000" "h2 new 32 1 10000" "h3 new 32 1 10000"; do
      read -r protocol mode connections streams count <<< "$what"
      start
      before=$(ticks)
      rate=$(load $protocol 127.0.0.1:$port "$folder" "$mode" "$connections" "$count" "$streams")
      cpu=$(echo "$(ticks) $before $count" | awk '{printf "%.1f", ($1 - $2) * 10000 / $3}')
      echo "$protocol,$mode,$connections,$streams,$round,$rate,$cpu,$(($(kib VmHWM) / 1024))"
      stop
    done
  done
  echo "protocol,what,connections,streams of each,KiB for each connection"
  for what in "https idle 2000 0" "h2 idle 2000 0" "h3 idle 2000 0" "h2 hold 100 99"; do
    read -r protocol mode connections streams <<< "$what"
    start
    rest=$(kib VmRSS)
    coproc load $protocol 127.0.0.1:$port "$folder" "$mode" "$connections" 0 "$streams"
    # Once `coproc` ends, its variables are gone.
    input=${COPROC[1]}
    client=$COPROC_PID
    read -r _ <&"${COPROC[0]}"
    echo "$protocol,$mode,$connections,$streams,$(echo "$(kib VmRSS) $rest $connections" | awk '{printf "%.1f", ($1 - $2) / $3}')"
    echo >&"$input"
    wait "$client" || true
    stop
  done
} 2>&1 | tee "$out/summary.csv"

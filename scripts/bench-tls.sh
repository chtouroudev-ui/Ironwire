#!/bin/bash
# What HTTPS costs next to HTTP in `ironwire-web`: requests on connections that stay open,
# new connections with a whole handshake, and memory of connections that wait. Client and
# server share the machine, so CPU time of the server says more than requests per second.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/bench-tls.sh [ROUNDS]
# Needs cargo, and a quiet machine. Everything is on 127.0.0.1. Writes to
# bench/results/bench-tls/.

set -euo pipefail
ulimit -n 8192
rounds=${1:-3}
port=18084
address=127.0.0.1:$port
out=bench/results/bench-tls
mkdir -p "$out"
(cd framework && cargo build --release --locked -q -p ironwire-web --features tls --examples) >&2
demo=framework/target/release/examples/demo
load=framework/target/release/examples/load_tls
export LD_LIBRARY_PATH=framework/core-lib

folder=$(mktemp -d)
trap 'rm -rf "$folder"' EXIT
"$load" certificate "$folder"

start() {
  local tls=()
  [ "$1" = http ] || tls=(TLS_CERT_FILE="$folder/cert" TLS_KEY_FILE="$folder/key")
  env PORT=$port ACCESS_LOG=false MAX_CONNECTIONS_PER_ADDRESS=0 "${tls[@]}" "$demo" > "$folder/log" 2>&1 &
  pid=$!
  sleep 1
  kill -0 "$pid" || { cat "$folder/log"; exit 1; }
}
stop() { kill "$pid"; wait "$pid" 2>/dev/null || true; pid=; }
# User and system time so far, in ticks of 10 ms.
ticks() { awk '{print $14 + $15}' "/proc/$pid/stat"; }
kib() { awk '$1 == "VmRSS:" {print $2}' "/proc/$pid/status"; }

{
  # Here, since this part is a shell of its own.
  pid=
  trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null || true' EXIT
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "commit: $(git describe --always --dirty)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //'), $(nproc) threads"
  echo "kernel: $(uname -r)"
  echo "load average before: $(cut -d' ' -f1-3 /proc/loadavg)"
  echo "scheme,what,connections,threads of the client,round,requests/s,server cpu us/request"
  for round in $(seq "$rounds"); do
    # A client with 2 threads leaves the server room; with all, both want the whole machine.
    for what in "keep 64 1000000 $(nproc)" "new 32 20000 $(nproc)" "new 32 20000 2"; do
      read -r mode connections count threads <<< "$what"
      # Ports of closed connections wait a minute: leave some for the next run.
      for scheme in http https; do
        start $scheme
        before=$(ticks)
        rate=$(TOKIO_WORKER_THREADS=$threads "$load" $scheme $address "$folder" "$mode" "$connections" "$count")
        echo "$scheme,$mode,$connections,$threads,$round,$rate,$(echo "$(ticks) $before $count" | awk '{printf "%.1f", ($1 - $2) * 10000 / $3}')"
        stop
        [ "$mode" = keep ] || sleep 65
      done
    done
  done
  echo "scheme,connections that wait,KiB each"
  for scheme in http https; do
    start $scheme
    rest=$(kib)
    coproc "$load" $scheme $address "$folder" idle 2000 0
    # Once `coproc` ends, its variables are gone.
    input=${COPROC[1]}
    client=$COPROC_PID
    read -r _ <&"${COPROC[0]}"
    echo "$scheme,2000,$(echo "$(kib) $rest" | awk '{printf "%.1f", ($1 - $2) / 2000}')"
    echo >&"$input"
    wait "$client" || true
    stop
  done
} 2>&1 | tee "$out/summary.csv"

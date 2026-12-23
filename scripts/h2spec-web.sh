#!/bin/bash
# Runs h2spec, the conformance tests for HTTP/2 (RFC 7540) and HPACK, against the demo of
# ironwire-web (framework/ironwire-web/examples/demo.rs) over HTTPS.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/h2spec-web.sh [FOLDER_OF_THE_EXAMPLES]
# Needs docker, and cargo unless the examples are built (with the feature `http2`). Everything is
# on 127.0.0.1. Writes to bench/results/h2spec-web/, and exits with status 1 if a test failed or
# the server ended or logged an error.

set -euo pipefail
image=summerwind/h2spec@sha256:5f4a65c30cae8569558ced048b4bfe0dcf01a221e36767ae504ccd8348a7aeb0
port=18084
out=bench/results/h2spec-web
mkdir -p "$out"
examples=${1:-}
if [ -z "$examples" ]; then
  (cd framework && cargo build --release --locked -q -p ironwire-web --features http2 --examples) >&2
  examples=framework/target/release/examples
fi
export LD_LIBRARY_PATH=framework/core-lib

folder=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null || true; rm -rf "$folder"' EXIT
"$examples/load_tls" certificate "$folder"
env PORT=$port ACCESS_LOG=false MAX_CONNECTIONS_PER_ADDRESS=0 \
  TLS_CERT_FILE="$folder/cert" TLS_KEY_FILE="$folder/key" "$examples/demo" > "$out/server.log" 2>&1 &
pid=$!
sleep 1

docker run --rm --network host --name ironwire-h2spec "$image" \
  --strict --tls --insecure --host 127.0.0.1 --port $port --timeout 5 > "$out/summary.txt" 2>&1 || true
kill -0 "$pid"
tail -n 1 "$out/summary.txt"
if grep -E "ERROR|panicked" "$out/server.log"; then exit 1; fi
grep -q " 0 failed" "$out/summary.txt"

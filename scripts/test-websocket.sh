#!/bin/bash
# Lets the Autobahn test suite judge framework/ironwire-websocket: about 300 cases of what
# a client can do right and wrong. Needs Docker and cargo, and the port 55441.
#
# Usage, from the repository root:
#   scripts/test-websocket.sh
# IRONWIRE_AUTOBAHN_IMAGE changes the image.

set -euo pipefail
image=${IRONWIRE_AUTOBAHN_IMAGE:-crossbario/autobahn-testsuite:25.10.1}
work=framework/target/autobahn

(cd framework && cargo build --release --locked -p ironwire-websocket --example echo)
rm -rf "$work"
mkdir -p "$work"
# Not the cases about compression, which the crate does not have.
cat > "$work/spec.json" <<'SPEC'
{
  "outdir": "/work/reports",
  "servers": [{"agent": "ironwire", "url": "ws://127.0.0.1:55441/"}],
  "cases": ["*"],
  "exclude-cases": ["12.*", "13.*"]
}
SPEC
HOST=127.0.0.1 PORT=55441 ACCESS_LOG=false framework/target/release/examples/echo > "$work/echo.log" 2>&1 &
server=$!
trap 'kill $server; docker rm --force ironwire-autobahn > /dev/null 2>&1 || true' EXIT
sleep 1
docker run --rm --name ironwire-autobahn --network host --user "$(id -u):$(id -g)" \
  --volume "$PWD/$work:/work" "$image" wstest --mode fuzzingclient --spec /work/spec.json > "$work/suite.log"
python3 - "$work/reports/index.json" <<'CHECK'
import json, sys
cases = json.load(open(sys.argv[1]))["ironwire"]
# NON-STRICT is a server that finds out later than it could, INFORMATIONAL has no right answer.
fine = {"OK", "NON-STRICT", "INFORMATIONAL"}
bad = [name for name, it in cases.items() if it["behavior"] not in fine or it["behaviorClose"] not in fine]
for kind in sorted(fine):
    print(kind, sum(it["behavior"] == kind for it in cases.values()))
if bad or len(cases) < 290:
    sys.exit(f"{len(cases)} cases, failed: {bad}")
print(f"{len(cases)} cases, none failed")
CHECK

#!/bin/bash
# Starts Grafana with its stores (scripts/observability.sh) and an application (scripts/soak.sh), and checks
# that what the application says arrives: each query of each dashboard, the alerts, and the way from a trace
# to its log and back (scripts/test-observability.py). Then it removes what it has started, but not a Grafana
# that was there before.
#
# Usage, from the repository root, after `cargo build --release --locked -p soak` in framework/:
#   scripts/test-observability.sh

set -euo pipefail
kit=framework/observability
folder=$(mktemp -d)
# Another name each time, or it would be content with what the last one has sent.
export SOAK_NAME=ironwire-soak-check-$$ SOAK_NETWORK=ironwire-observability
# A trace of each request, and a line in the log for each, or it would take hours to see both.
export SOAK_TRACES=1 SOAK_LOG=info SOAK_METRICS_MS=5000
was_there=$(docker ps --quiet --filter name=^ironwire-obs-grafana$)
end() {
  code=$?
  [ $code = 0 ] || docker logs --tail 20 "$SOAK_NAME-app" >&2 || true
  scripts/soak.sh remove
  [ -n "$was_there" ] || scripts/observability.sh remove
  rm -rf "$folder"
  exit $code
}
trap end EXIT
scripts/observability.sh start
scripts/soak.sh start "$folder"
# Also from this machine, nobody gets to the stores without the certificate.
for name in prometheus tempo loki; do
  address=$(docker inspect "ironwire-obs-$name" --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}')
  python3 scripts/test-observability-doors.py "$name" "$address"
done
python3 scripts/test-observability.py "http://127.0.0.1:${GRAFANA_PORT:-3000}" "$kit/.secrets/password" "$SOAK_NAME"
scripts/soak.sh heap "$folder" | head -5

#!/bin/bash
# Grafana with metrics, traces, logs and alerts of applications, on this machine: framework/observability.
#
# Usage, from the repository root:
#   scripts/observability.sh start     starts it, or goes on with it
#   scripts/observability.sh stop      stops it, and keeps what it has
#   scripts/observability.sh remove    stops it, and deletes what it has and the password
# Then http://127.0.0.1:3000, user `admin`. The password is made at the first start, and is in
# framework/observability/.secrets/password, which git ignores. GRAFANA_PORT and OTLP_PORT change the ports.
#
# Needs Docker with Compose, 2.3 GB of memory at most, and about 2 GB of disk for the images. What it keeps
# has limits: 30 days or METRICS_DISK (2GB) of metrics, 7 days of logs and 3 of traces.

set -euo pipefail
kit=framework/observability
[ -f "$kit/compose.yaml" ] || { echo "run this from the root of the repository" >&2; exit 2; }
compose=(docker compose --project-directory "$kit" -f "$kit/compose.yaml")

case ${1:-} in
  start)
    if [ ! -s "$kit/.secrets/password" ]; then
      # Others on this machine cannot get into the directory. Grafana gets only the file, as a user that is
      # nobody here, so the file itself can be read.
      mkdir -p "$kit/.secrets"
      chmod 700 "$kit/.secrets"
      openssl rand -hex 16 | tr -d '\n' > "$kit/.secrets/password"
      chmod 444 "$kit/.secrets/password"
    fi
    # What is mounted has to be readable for them too, whatever the umask was.
    chmod -R a+rX "$kit"/{*.yaml,grafana}
    "${compose[@]}" up --detach --quiet-pull
    for _ in $(seq 240); do
      if curl -sf "http://127.0.0.1:${GRAFANA_PORT:-3000}/api/health" > /dev/null; then
        echo "Grafana is on http://127.0.0.1:${GRAFANA_PORT:-3000}, user admin; its password is in $kit/.secrets/password"
        echo "For an application: OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:${OTLP_PORT:-4318} OTEL_LOGS_EXPORTER=otlp"
        exit 0
      fi
      sleep 1
    done
    "${compose[@]}" ps --all >&2
    "${compose[@]}" logs --tail 20 >&2
    exit 1
    ;;
  stop)
    "${compose[@]}" stop
    ;;
  remove)
    # Compose wants the file, also to delete.
    mkdir -p "$kit/.secrets" && touch "$kit/.secrets/password" 2> /dev/null || true
    "${compose[@]}" down --volumes
    rm -rf "$kit/.secrets"
    ;;
  *)
    echo "usage: $0 start | stop | remove" >&2
    exit 2
    ;;
esac

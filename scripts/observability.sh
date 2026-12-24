#!/bin/bash
# Grafana with metrics, traces, logs and alerts of applications, on this machine: framework/observability.
#
# Usage, from the repository root:
#   scripts/observability.sh start     starts it, or goes on with it
#   scripts/observability.sh stop      stops it, and keeps what it has
#   scripts/observability.sh remove    stops it, and deletes what it has, the password and the certificate
# Then http://127.0.0.1:3000, user `admin`. The password is made at the first start, and is in
# framework/observability/.secrets/password, which git ignores. GRAFANA_PORT and OTLP_PORT change the ports.
#
# On Linux, each user of the machine gets to the addresses of the containers. The stores behind Grafana answer
# only who has the certificate that is made at the first start, beside the password, and is good for 10 years.
#
# Needs Docker with Compose, 2.3 GB of memory at most, and about 2 GB of disk for the images. What it keeps
# has limits: 30 days or METRICS_DISK (2GB) of metrics, 7 days of logs and 3 of traces.

set -euo pipefail
kit=framework/observability
[ -f "$kit/compose.yaml" ] || { echo "run this from the root of the repository" >&2; exit 2; }
compose=(docker compose --project-directory "$kit" -f "$kit/compose.yaml")

# One for the collector, the stores and Grafana. The key of its authority is not kept, so there is no second one.
# In a shell of its own, so that the folder with that key goes away however this ends.
make_certificate() (
  new=$(mktemp -d)
  trap 'rm -rf "$new"' EXIT
  request() {
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 3650 "$@" 2> "$new/errors" && return
    cat "$new/errors" >&2
    echo "The certificate for the kit needs OpenSSL 3 or newer. Here is: $(openssl version 2>&1)" >&2
    exit 1
  }
  request -subj "/CN=ironwire-observability" -addext "keyUsage=critical,keyCertSign" \
    -keyout "$new/authority" -out "$new/ca"
  request -subj "/CN=ironwire-observability-part" -CA "$new/ca" -CAkey "$new/authority" \
    -addext "basicConstraints=critical,CA:false" -addext "subjectAltName=DNS:prometheus,DNS:tempo,DNS:loki" \
    -addext "extendedKeyUsage=serverAuth,clientAuth" -keyout "$new/key" -out "$new/certificate"
  # The certificate is the last one: where it is, the others are too.
  for file in ca key certificate; do
    install -m 444 "$new/$file" "$kit/.secrets/$file"
  done
)

case ${1:-} in
  start)
    # Others on this machine cannot get into the directory. The containers get only the files, as users that
    # are nobody here, so the files themselves can be read.
    mkdir -p "$kit/.secrets"
    chmod 700 "$kit/.secrets"
    if [ ! -s "$kit/.secrets/password" ]; then
      openssl rand -hex 16 | tr -d '\n' > "$kit/.secrets/password"
      chmod 444 "$kit/.secrets/password"
    fi
    if ! openssl x509 -checkend 2592000 -noout -in "$kit/.secrets/certificate" > /dev/null 2>&1; then
      make_certificate
    fi
    # So that Compose begins those anew that have another one.
    CERTIFICATE=$(sha256sum < "$kit/.secrets/certificate" | head -c 16)
    export CERTIFICATE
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
    mkdir -p "$kit/.secrets" && (cd "$kit/.secrets" && touch password ca certificate key) 2> /dev/null || true
    "${compose[@]}" down --volumes
    rm -rf "$kit/.secrets"
    ;;
  *)
    echo "usage: $0 start | stop | remove" >&2
    exit 2
    ;;
esac

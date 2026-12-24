#!/bin/bash
# An application that runs for weeks with clients that check its answers (framework/examples/soak,
# docs/soak.md), in three containers with small limits. They share a network of their own without
# a way out, and publish no port.
#
# Usage, from the repository root:
#   scripts/soak.sh start FOLDER    begins, or goes on; what was seen is in FOLDER/results
#   scripts/soak.sh status FOLDER   the containers, and the last lines of what was seen
#   scripts/soak.sh heap FOLDER     which functions of the application hold its memory
#   scripts/soak.sh clients FOLDER  takes the clients of a new build, and leaves the application and its
#                                   database alone
#   scripts/soak.sh stop            stops them, and keeps everything
#   scripts/soak.sh remove          deletes the containers, the network and the database, but not
#                                   FOLDER
# The first `start` copies the program into FOLDER, and needs it: after scripts/build-core.sh,
#   (cd framework && cargo build --release --locked -p soak)
# SOAK_NAME (ironwire-soak) is how the containers begin, to have two beside each other. With
# SOAK_NETWORK=ironwire-observability the application also sends its metrics, its log and one trace in 100 to
# what scripts/observability.sh started. `heap FOLDER` prints which functions hold its memory.
# SOAK_COMMIT says of which commit new clients are, where there is no repository. SOAK_RESTART_SECONDS (21600) is how often the database stops, in turn in order and by a crash.

set -euo pipefail
name=${SOAK_NAME:-ironwire-soak}
network=${SOAK_NETWORK:-}
every=${SOAK_RESTART_SECONDS:-21600}
postgres=postgres:17.12-alpine
base=gcr.io/distroless/cc-debian13:nonroot
folder=${2:-}
if [ "${1:-}" = start ] || [ "${1:-}" = status ] || [ "${1:-}" = heap ] || [ "${1:-}" = clients ]; then
  [ -n "$folder" ] || { echo "usage: $0 $1 FOLDER" >&2; exit 2; }
  folder=$(realpath -m "$folder")
fi
exists() { docker container inspect "$1" > /dev/null 2>&1; }

# Its clients run the program in this folder.
make_load() {
  docker create --name "$name-load" "${limits[@]}" --memory 128m --memory-swap 128m --read-only \
    --cap-drop ALL --volume "$1:/app:ro" --volume "$folder/results:/results" \
    --env RUST_LOG=warn "$base" /app/soak load /app /results > /dev/null
}

# What each container may use. The log of one has 2 files of 5 MB.
limits=(--network "$name" --restart unless-stopped --cpus 0.5 --cpu-shares 64 --pids-limit 100
  --log-opt max-size=5m --log-opt max-file=2 --security-opt no-new-privileges)

# Stops the database now and then, and starts it again after 15 seconds.
read -r -d '' keeper <<'K' || true
stop() { kill -INT "$pid" 2> /dev/null; wait "$pid"; exit 0; }
trap stop TERM INT
how=INT
while true; do
  docker-entrypoint.sh postgres -c max_connections=40 -c shared_buffers=64MB -c max_wal_size=256MB \
    -c checkpoint_timeout=15min -c log_min_messages=error &
  pid=$!
  sleep "$EVERY" &
  wait -n "$pid" $! || true
  # INT ends it in order, QUIT without a word to anybody.
  kill -"$how" "$pid" 2> /dev/null || true
  [ "$how" = INT ] && how=QUIT || how=INT
  wait "$pid" || true
  sleep 15 &
  wait $!
done
K

case ${1:-} in
  start)
    program=framework/target/release/soak
    if [ ! -e "$folder/app/soak" ]; then
      umask 022
      mkdir -p "$folder/app" "$folder/results"
      cp "$program" framework/core-lib/libironwire_core.so "$folder/app/"
      git describe --always --dirty > "$folder/commit"
      "$folder/app/soak" certificate "$folder/app"
      # Read by a user of the containers that is not the one here. It is worth nothing elsewhere.
      chmod 644 "$folder/app/key"
      chmod 777 "$folder/results"
      # For `heap`. The file is only for whoever starts it.
      (umask 077 && echo "MANAGEMENT_TOKEN=$(openssl rand -hex 32)" > "$folder/token")
    fi
    docker network inspect "$name" > /dev/null 2>&1 || docker network create --internal "$name" > /dev/null
    if ! exists "$name-db"; then
      # It can only be reached from the network of these containers.
      docker create --name "$name-db" "${limits[@]}" --network-alias db --memory 384m --memory-swap 384m \
        --volume "$name-db:/var/lib/postgresql/data" --env EVERY="$every" --env POSTGRES_USER=soak \
        --env POSTGRES_PASSWORD=soak "$postgres" bash -c "$keeper" > /dev/null
    fi
    if ! exists "$name-app"; then
      sends=()
      if [ -n "$network" ]; then
        sends=(--env OTEL_EXPORTER_OTLP_ENDPOINT=http://collector:4318 --env OTEL_LOGS_EXPORTER=otlp
          --env OTEL_SERVICE_NAME="$name" --env OTEL_TRACES_SAMPLER=parentbased_traceidratio
          --env OTEL_TRACES_SAMPLER_ARG="${SOAK_TRACES:-0.01}"
          --env OTEL_METRIC_EXPORT_INTERVAL="${SOAK_METRICS_MS:-60000}")
      fi
      docker create --name "$name-app" "${limits[@]}" --network-alias app --memory 256m --memory-swap 256m \
        --read-only --cap-drop ALL --volume "$folder/app:/app:ro" --env HOST=0.0.0.0 --env PORT=8080 \
        --env HTTPS_PORT=8443 --env TLS_CERT_FILE=/app/cert --env TLS_KEY_FILE=/app/key \
        --env DATABASE_URL=postgres://soak:soak@db/soak --env POOL_SIZE=8 \
        --env RUST_LOG="${SOAK_LOG:-warn}" --env MANAGEMENT_ADDRESS=0.0.0.0:8090 --env-file "$folder/token" "${sends[@]}" \
        "$base" /app/soak app > /dev/null
      [ -z "$network" ] || docker network connect "$network" "$name-app"
    fi
    if ! exists "$name-load"; then
      make_load "$folder/app"
    fi
    docker start "$name-db" "$name-app" "$name-load" > /dev/null
    echo "$name runs, from commit $(cat "$folder/commit")"
    ;;
  clients)
    exists "$name-app" || { echo "$name does not run" >&2; exit 1; }
    new=$folder/clients-${SOAK_COMMIT:-$(git describe --always --dirty)}
    umask 022
    mkdir -p "$new"
    cp framework/target/release/soak framework/core-lib/libironwire_core.so "$folder/app/cert" "$new/"
    ! exists "$name-load" || docker rm --force "$name-load" > /dev/null
    make_load "$new"
    docker start "$name-load" > /dev/null
    echo "$(date -u +%s) the clients are of ${new##*-} now" >> "$folder/clients"
    ;;
  status)
    docker ps --all --filter "name=^$name-" --format '{{.Names}}: {{.Status}}'
    docker stats --no-stream --format '{{.Name}}: {{.CPUPerc}}, {{.MemUsage}}' "$name-db" "$name-app" "$name-load"
    echo "commit $(cat "$folder/commit"), $(du -sh "$folder/results" | cut -f1) of results"
    (head -n 1 "$folder/results/minutes.csv"; tail -n +2 "$folder/results/minutes.csv" | tail -n 5)
    tail -n 10 "$folder/results/events.log"
    ;;
  heap)
    # From the network of the containers, since they publish no port.
    where=$(docker inspect --format "{{(index .NetworkSettings.Networks \"$name\").IPAddress}}" "$name-app")
    curl -sS --fail-with-body --config - "http://$where:8090/heap" <<< "header = \"Authorization: Bearer $(cut -d= -f2 "$folder/token")\""
    ;;
  stop) docker stop "$name-load" "$name-app" "$name-db" > /dev/null ;;
  remove)
    for one in load app db; do
      ! exists "$name-$one" || docker rm --force "$name-$one" > /dev/null
    done
    docker volume rm "$name-db" > /dev/null 2>&1 || true
    docker network rm "$name" > /dev/null 2>&1 || true
    ;;
  *)
    echo "usage: $0 start FOLDER | clients FOLDER | status FOLDER | heap FOLDER | stop | remove" >&2
    exit 2
    ;;
esac

#!/bin/bash
# An application that runs for weeks with clients that check its answers (framework/examples/soak,
# docs/soak.md), in three containers with small limits. They share a network of their own without
# a way out, and publish no port.
#
# Usage, from the repository root:
#   scripts/soak.sh start FOLDER    begins, or goes on; what was seen is in FOLDER/results
#   scripts/soak.sh status FOLDER   the containers, and the last lines of what was seen
#   scripts/soak.sh stop            stops them, and keeps everything
#   scripts/soak.sh remove          deletes the containers, the network and the database, but not
#                                   FOLDER
# The first `start` copies the program into FOLDER, and needs it: after scripts/build-core.sh,
#   (cd framework && cargo build --release --locked -p soak)
# SOAK_RESTART_SECONDS (21600) is how often the database stops, in turn in order and by a crash.

set -euo pipefail
name=ironwire-soak
every=${SOAK_RESTART_SECONDS:-21600}
postgres=postgres:17.12-alpine
base=gcr.io/distroless/cc-debian13:nonroot
folder=${2:-}
if [ "${1:-}" = start ] || [ "${1:-}" = status ]; then
  [ -n "$folder" ] || { echo "usage: $0 $1 FOLDER" >&2; exit 2; }
  folder=$(realpath -m "$folder")
fi
exists() { docker container inspect "$1" > /dev/null 2>&1; }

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
    fi
    docker network inspect "$name" > /dev/null 2>&1 || docker network create --internal "$name" > /dev/null
    if ! exists "$name-db"; then
      # It can only be reached from the network of these containers.
      docker create --name "$name-db" "${limits[@]}" --network-alias db --memory 384m --memory-swap 384m \
        --volume "$name-db:/var/lib/postgresql/data" --env EVERY="$every" --env POSTGRES_USER=soak \
        --env POSTGRES_PASSWORD=soak "$postgres" bash -c "$keeper" > /dev/null
    fi
    if ! exists "$name-app"; then
      docker create --name "$name-app" "${limits[@]}" --network-alias app --memory 256m --memory-swap 256m \
        --read-only --cap-drop ALL --volume "$folder/app:/app:ro" --env HOST=0.0.0.0 --env PORT=8080 \
        --env HTTPS_PORT=8443 --env TLS_CERT_FILE=/app/cert --env TLS_KEY_FILE=/app/key \
        --env DATABASE_URL=postgres://soak:soak@db/soak --env POOL_SIZE=8 --env ACCESS_LOG=false \
        --env RUST_LOG=warn "$base" /app/soak app > /dev/null
    fi
    if ! exists "$name-load"; then
      docker create --name "$name-load" "${limits[@]}" --memory 128m --memory-swap 128m --read-only \
        --cap-drop ALL --volume "$folder/app:/app:ro" --volume "$folder/results:/results" \
        --env RUST_LOG=warn "$base" /app/soak load /app /results > /dev/null
    fi
    docker start "$name-db" "$name-app" "$name-load" > /dev/null
    echo "$name runs, from commit $(cat "$folder/commit")"
    ;;
  status)
    docker ps --all --filter "name=^$name-" --format '{{.Names}}: {{.Status}}'
    docker stats --no-stream --format '{{.Name}}: {{.CPUPerc}}, {{.MemUsage}}' "$name-db" "$name-app" "$name-load"
    echo "commit $(cat "$folder/commit"), $(du -sh "$folder/results" | cut -f1) of results"
    (head -n 1 "$folder/results/minutes.csv"; tail -n +2 "$folder/results/minutes.csv" | tail -n 5)
    tail -n 10 "$folder/results/events.log"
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
    echo "usage: $0 start FOLDER | status FOLDER | stop | remove" >&2
    exit 2
    ;;
esac

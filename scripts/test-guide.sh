#!/bin/bash
# Follows docs/getting-started.md from a clean clone: runs each of its commands
# as it is written, but for the core, which it takes from framework/core-lib, and
# those that need a server, and checks what they answer. Then clippy on the new
# application, who runs the container, and whether the files that the guide takes to
# a server are enough.
#
# Usage, from the repository root, after scripts/fetch-core.sh or scripts/build-core.sh:
#   scripts/test-guide.sh
# Needs what the guide needs, clippy, and that the ports 5433, 8080 and 8443 are free. It works
# in framework/target/guide, and deletes that and its containers at the end. It
# tests what is committed.

set -euo pipefail
export COMPOSE_PROJECT_NAME=ironwire-guide
root=$PWD
work=$root/framework/target/guide
server=
finish() {
  [ -z "$server" ] || kill "$server" 2> /dev/null || true
  if [ -d "$work/notes" ]; then
    (cd "$work/notes" && docker compose --profile https down --volumes > /dev/null 2>&1) || true
  fi
  docker image rm notes > /dev/null 2>&1 || true
  rm -rf "$work"
}
trap finish EXIT
rm -rf "$work"
mkdir -p "$work"
git clone -q "$root" "$work/ironwire"
mkdir "$work/ironwire/framework/core-lib"
cp framework/core-lib/libironwire_core.so "$work/ironwire/framework/core-lib/"

# The commands: each block between ```sh and ``` is a file, 1.sh and so on.
awk -v out="$work" '/^```sh$/ {n++; on = 1; next} /^```$/ {on = 0} on {print > (out "/" n ".sh")}' \
  "$work/ironwire/docs/getting-started.md"
[ "$(cat "$work/1.sh" "$work/2.sh")" = "scripts/fetch-core.sh
scripts/build-core.sh" ]
[ "$(ls "$work"/*.sh | wc -l)" = 13 ]
block() {
  echo "--- block $1"
  # In this shell, as in one terminal: `cd` and the variables stay.
  set -x
  # shellcheck source=/dev/null
  . "$work/$1.sh"
  { set +x; } 2> /dev/null
}
expect() {
  if ! grep -qF -- "$1" "$work/answers"; then
    echo "\"$1\" is missing in:" >&2
    cat "$work/answers" >&2
    exit 1
  fi
}

cd "$work/ironwire"
block 3
block 4
cargo clippy --all-targets -- -D warnings
# What the user of the application cannot do.
sql() { docker compose exec -T -e PGPASSWORD="$APP_PASSWORD" db psql -h 127.0.0.1 -U app -Atc "$2" "$1" 2>&1 || true; }
rights="rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls"
[ "$(sql notes "SELECT $rights FROM pg_roles WHERE rolname = 'app'")" = f ]
for database in postgres template1; do
  sql "$database" "SELECT 1" | grep -q "permission denied for database"
done
sql notes "CREATE DATABASE more" | grep -q "permission denied"
sql notes "COPY (SELECT 1) TO PROGRAM 'true'" | grep -q "permission denied"
echo "--- block 5, in another terminal"
[ "$(cat "$work/5.sh")" = "cargo run" ]
cargo run &
server=$!
for _ in $(seq 600); do
  curl -sf http://127.0.0.1:8080/ready > /dev/null && break
  sleep 0.5
done
block 6 > "$work/answers"
expect "201 Created"
expect "location: /notes/1"
expect '{"id":1,"title":"Milk","text":"2 litres"}'
expect '[{"id":1,"title":"Milk","text":"2 litres"}]'
block 7 > "$work/answers"
expect '"status":422'
expect '"field":"title"'
kill -INT "$server"
wait "$server"
server=
block 8 > "$work/answers"
expect '"status":"ok"'
user=$(docker inspect --format '{{.Config.User}}' "$(docker compose ps -q app)")
echo "the container runs as $user"
[ "$user" = 65532 ] || [ "$user" = nonroot ] || [ "$user" = 65532:65532 ]
docker compose top app | tail -1
docker compose stop app
[ "$(docker inspect --format '{{.State.ExitCode}}' "$(docker compose ps -aq app)")" = 0 ]
docker image inspect --format 'the image has {{.Size}} bytes' notes
block 9
block 10
block 11
cargo clippy --all-targets -- -D warnings
block 12 > "$work/answers"
expect '{"notes":0}'
curl -s -H 'Content-Type: application/json' -d '{"title": "Bread"}' http://127.0.0.1:8080/notes
block 13
curl -sf http://127.0.0.1:8080/notes > "$work/answers"
expect '"title":"Bread"'
# On a server: only the image and these files, and nothing to build it from.
docker compose --profile https down
mkdir -p "$work/server/notes"
cp compose.yaml Caddyfile roles.sh .env "$work/server/notes/"
cd "$work/server/notes"
sed -i "s|$work/ironwire/framework|/nowhere|" compose.yaml
docker compose --profile https up --wait --no-build
curl -sk --retry 20 --retry-all-errors --fail https://localhost:8443/notes > "$work/answers"
expect '"title":"Bread"'
echo "the guide works"

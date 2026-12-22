#!/bin/bash
# Follows docs/getting-started.md from a clean clone: runs each of its commands
# as it is written, but for the build of the core, which it takes from
# framework/core-lib, and checks what they answer. Then clippy on the new
# application, and who runs the container.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/test-guide.sh
# Needs what the guide needs, and that the ports 5433 and 8080 are free. It works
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
    (cd "$work/notes" && docker compose down --volumes > /dev/null 2>&1) || true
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
[ "$(cat "$work/1.sh")" = scripts/build-core.sh ]
[ "$(ls "$work"/*.sh | wc -l)" = 8 ]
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
block 2
block 3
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
echo "--- block 4, in another terminal"
[ "$(cat "$work/4.sh")" = "cargo run" ]
cargo run &
server=$!
for _ in $(seq 600); do
  curl -sf http://127.0.0.1:8080/ready > /dev/null && break
  sleep 0.5
done
block 5 > "$work/answers"
expect "201 Created"
expect "location: /notes/1"
expect '{"id":1,"title":"Milk","text":"2 litres"}'
expect '[{"id":1,"title":"Milk","text":"2 litres"}]'
block 6 > "$work/answers"
expect '"status":422'
expect '"field":"title"'
kill -INT "$server"
wait "$server"
server=
block 7 > "$work/answers"
expect '"status":"ok"'
user=$(docker inspect --format '{{.Config.User}}' "$(docker compose ps -q app)")
echo "the container runs as $user"
[ "$user" = 65532 ] || [ "$user" = nonroot ] || [ "$user" = 65532:65532 ]
docker compose top app | tail -1
docker compose stop app
[ "$(docker inspect --format '{{.State.ExitCode}}' "$(docker compose ps -aq app)")" = 0 ]
docker image inspect --format 'the image has {{.Size}} bytes' notes
block 8
echo "the guide works"

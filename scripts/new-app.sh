#!/bin/bash
# Makes a new application out of framework/starter: a service with a
# PostgreSQL database, its tests and its container image.
#
# Usage: scripts/new-app.sh DIRECTORY
# The last part of DIRECTORY, which must not exist yet, is the name of the
# application. The application uses the crates of this checkout, and the core in
# framework/core-lib (scripts/build-core.sh), so leave them where they are.

set -euo pipefail
if [ $# != 1 ]; then
  echo "usage: $0 DIRECTORY" >&2
  exit 2
fi
directory=$1
name=$(basename "$directory")
framework=$(cd "$(dirname "$0")/../framework" && pwd)
if ! [[ $name =~ ^[a-z][a-z0-9-]{0,40}$ ]] || [[ $name == *- || $name == starter || $name == test ]]; then
  echo "$name is no good name: use small letters, digits and -, beginning with a letter" >&2
  exit 2
fi
if [ -e "$directory" ]; then
  echo "$directory exists already" >&2
  exit 1
fi
if [[ $framework == *[\ \"\&\|\\]* ]]; then
  echo "the path $framework has a character that this script cannot handle" >&2
  exit 1
fi
if [ ! -f "$framework/core-lib/libironwire_core.so" ]; then
  echo "there is no $framework/core-lib/libironwire_core.so: run scripts/build-core.sh first" >&2
  exit 1
fi

mkdir -p "$directory"
(cd "$framework/starter" && tar cf - --exclude=./target --exclude=./.env .) | tar xf - -C "$directory"
cp "$framework/Cargo.lock" "$framework/rust-toolchain.toml" "$directory/"
cd "$directory"
sed -i "s|\"\\.\\./ironwire-|\"$framework/ironwire-|" Cargo.toml
sed -i "s|\"\\.\\./core-lib\", relative = true|\"$framework/core-lib\"|" .cargo/config.toml
sed -i "s|\"\\.\\./\"|\"$framework\"|g; s|\"\\.\\./\\.\\./ffi\"|\"${framework%/framework}/ffi\"|" compose.yaml
sed -i "s|\`\.\./|\`$framework/|g" AGENTS.md
sed -i "s/starter/$name/g" Cargo.toml Dockerfile README.md compose.yaml
sed -i "s/starter/${name//-/_}/g" src/main.rs tests/api.rs
# PostgreSQL reads it as a user of its own.
chmod 644 roles.sh

password() { head -c 24 /dev/urandom | base64 | tr '+/' '-_'; }
app=$(password)
tests=$(password)
(
  umask 077
  cat > .env << EOF
# For this machine only. git ignores it.
POSTGRES_PASSWORD=$(password)
APP_PASSWORD=$app
TESTS_PASSWORD=$tests
DB_PORT=5433
APP_PORT=8080
DATABASE_URL=postgres://app:$app@127.0.0.1:5433/$name
TEST_DATABASE_URL=postgres://tests:$tests@127.0.0.1:5433/postgres
EOF
)
echo "$directory is ready: see its README.md"

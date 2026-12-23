#!/bin/bash
# A PostgreSQL for the tests of framework/: a Docker container of its own,
# published on 127.0.0.1 only, with a password made on the first start.
#
# Usage, from the repository root:
#   scripts/postgres.sh start    starts it, and creates it if there is none
#   scripts/postgres.sh stop     stops it, and keeps its data
#   scripts/postgres.sh remove   deletes the container and its data
# `start` writes TEST_DATABASE_URL to framework/.postgres.env, which only you
# can read and git ignores. IRONWIRE_PG_PORT and IRONWIRE_PG_IMAGE change the
# port (55433) and the image. For tests only: it never waits for the disk
# (fsync=off), so a crash of the machine can break its data. With the disk, every
# new connection waits for up to 2 seconds while another test creates a database.

set -euo pipefail
name=ironwire-postgres
port=${IRONWIRE_PG_PORT:-55433}
image=${IRONWIRE_PG_IMAGE:-postgres:17.12-alpine}
file=framework/.postgres.env

case ${1:-} in
  start)
    if ! docker container inspect "$name" > /dev/null 2>&1; then
      umask 077
      password=$(head -c 24 /dev/urandom | base64 | tr '+/' '-_')
      # From a file, so that the password is in no command line.
      printf 'POSTGRES_USER=ironwire\nPOSTGRES_DB=ironwire\nPOSTGRES_PASSWORD=%s\n' "$password" > "$file.new"
      docker create --name "$name" --env-file "$file.new" --publish "127.0.0.1:$port:5432" --shm-size 256m \
        "$image" postgres -c max_connections=200 -c fsync=off > /dev/null
      printf 'TEST_DATABASE_URL=postgres://ironwire:%s@127.0.0.1:%s/ironwire\n' "$password" "$port" > "$file"
      rm "$file.new"
    fi
    docker start "$name" > /dev/null
    # Over TCP: while it sets itself up, it only listens on a local socket.
    for _ in $(seq 100); do
      if docker exec "$name" pg_isready -q -h 127.0.0.1 -U ironwire; then
        echo "$name is ready on 127.0.0.1:$port; its address is in $file"
        exit
      fi
      sleep 0.3
    done
    echo "$name does not answer" >&2
    exit 1
    ;;
  stop) docker stop "$name" > /dev/null ;;
  remove)
    docker rm --force --volumes "$name" > /dev/null
    rm -f "$file"
    ;;
  *)
    echo "usage: $0 start | stop | remove" >&2
    exit 2
    ;;
esac

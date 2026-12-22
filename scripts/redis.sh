#!/bin/bash
# A Redis for the tests of framework/ironwire-redis and ironwire-security: a Docker
# container of its own, on 127.0.0.1 only, with a password made at each start.
#
# Usage, from the repository root:
#   scripts/redis.sh start     makes a new one, in the place of the last
#   scripts/redis.sh remove    deletes the container and its data
# `start` writes TEST_REDIS_URL to framework/.redis.env, which only you can read and git
# ignores. IRONWIRE_REDIS_PORT and IRONWIRE_REDIS_IMAGE change the port (55436) and the
# image, which can also be one of Valkey.

set -euo pipefail
name=ironwire-redis
port=${IRONWIRE_REDIS_PORT:-55436}
image=${IRONWIRE_REDIS_IMAGE:-redis:8-alpine}
file=framework/.redis.env

remove() {
  docker rm --force --volumes "$name" > /dev/null 2>&1 || true
  rm -f "$file" "$file.new"
}

case ${1:-} in
  start)
    remove
    umask 077
    password=$(head -c 24 /dev/urandom | base64 | tr '+/' '-_')
    printf 'REDISCLI_AUTH=%s\n' "$password" > "$file.new"
    # From the environment and standard input, so that the password is in no command line.
    docker run --detach --name "$name" --env-file "$file.new" --publish "127.0.0.1:$port:6379" --memory 512m --user redis \
      "$image" sh -c 'printf "requirepass %s\nsave \"\"\n" "$REDISCLI_AUTH" | exec redis-server -' > /dev/null
    rm "$file.new"
    for _ in $(seq 60); do
      if [ "$(docker exec "$name" redis-cli ping 2> /dev/null)" = PONG ]; then
        printf 'TEST_REDIS_URL=redis://:%s@127.0.0.1:%s/0\n' "$password" "$port" > "$file"
        echo "$name is ready on 127.0.0.1:$port; its address is in $file"
        exit
      fi
      sleep 0.5
    done
    echo "$name does not answer; see: docker logs $name" >&2
    exit 1
    ;;
  remove) remove ;;
  *)
    echo "usage: $0 start | remove" >&2
    exit 2
    ;;
esac

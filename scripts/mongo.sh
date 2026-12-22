#!/bin/bash
# A MongoDB for the tests of framework/ironwire-mongo: a Docker container of its
# own, on 127.0.0.1 only, with a password made at each start. It is a replica set
# of one server, since a transaction needs a replica set. Its data are in memory.
#
# Usage, from the repository root, on Linux:
#   scripts/mongo.sh start     makes a new one, in the place of the last
#   scripts/mongo.sh remove    deletes the container and its data
# `start` writes TEST_MONGODB_URL to framework/.mongo.env, which only you can read
# and git ignores. IRONWIRE_MONGO_PORT and IRONWIRE_MONGO_IMAGE change the port
# (55435) and the image.

set -euo pipefail
name=ironwire-mongo
port=${IRONWIRE_MONGO_PORT:-55435}
image=${IRONWIRE_MONGO_IMAGE:-mongo:8}
file=framework/.mongo.env

remove() {
  docker rm --force --volumes "$name" > /dev/null 2>&1 || true
  rm -rf "$file" "$file".*
}

# The password is in the environment of the container, and in no command line here.
ask() {
  docker exec "$name" bash -c 'mongosh --quiet --port "$0" -u ironwire -p "$MONGO_INITDB_ROOT_PASSWORD" --eval "$1"' \
    "$port" "$1" 2> /dev/null
}

case ${1:-} in
  start)
    remove
    umask 077
    password=$(head -c 24 /dev/urandom | base64 | tr '+/' '-_')
    printf 'MONGO_INITDB_ROOT_USERNAME=ironwire\nMONGO_INITDB_ROOT_PASSWORD=%s\n' "$password" > "$file.new"
    # The servers of a replica set know each other by a key.
    mkdir "$file.data"
    head -c 48 /dev/urandom | base64 > "$file.data/key"
    docker create --name "$name" --env-file "$file.new" --network host --memory 2g \
      --tmpfs /data/db:uid=999,gid=999 "$image" \
      --replSet ironwire --keyFile /etc/key --bind_ip 127.0.0.1 --port "$port" > /dev/null
    tar --create --owner=999 --group=999 --mode=400 --directory "$file.data" key | docker cp --quiet - "$name:/etc"
    rm -r "$file.new" "$file.data"
    docker start "$name" > /dev/null
    set="{_id: 'ironwire', members: [{_id: 0, host: '127.0.0.1:$port'}]}"
    for _ in $(seq 120); do
      # The first start makes the user, and is not the server yet.
      if ask "try { rs.initiate($set) } catch (e) {}; if (!db.hello().isWritablePrimary) quit(1)" > /dev/null; then
        printf 'TEST_MONGODB_URL=mongodb://ironwire:%s@127.0.0.1:%s/?authSource=admin&replicaSet=ironwire\n' \
          "$password" "$port" > "$file"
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

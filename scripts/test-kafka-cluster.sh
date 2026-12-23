#!/bin/bash
# Events through three Kafka servers of which one at a time is killed, stopped or cut off, while
# services go on: the test framework/ironwire-messaging/tests/kafka_cluster.rs.
#
# Usage, from the repository root, after scripts/build-core.sh or scripts/fetch-core.sh and
# scripts/postgres.sh start:
#   scripts/test-kafka-cluster.sh [TEST_PROGRAM]
# Needs docker, 3 GB of memory, and cargo unless the program is built. The servers are containers of
# their own on 127.0.0.1, without a password, and are deleted at the end. IRONWIRE_KAFKA_IMAGE
# changes the image, TEST_DATABASE_URL the database.

set -euo pipefail
name=ironwire-kafka
image=${IRONWIRE_KAFKA_IMAGE:-apache/kafka:4.4.0}
program=${1:-}
if [ -z "${TEST_DATABASE_URL:-}" ]; then
  # shellcheck disable=SC1091
  . framework/.postgres.env
fi
export TEST_DATABASE_URL

folder=$(mktemp -d)
remove() {
  docker rm --force --volumes "$name-1" "$name-2" "$name-3" > /dev/null 2>&1 || true
  docker network rm "$name" > /dev/null 2>&1 || true
}
trap 'remove; rm -rf "$folder"' EXIT
remove
docker network create "$name" > /dev/null
for id in 1 2 3; do
  # Each is broker and controller. An event is there once two of three have it.
  cat > "$folder/$id" <<CONF
process.roles=broker,controller
node.id=$id
controller.quorum.voters=1@$name-1:9094,2@$name-2:9094,3@$name-3:9094
controller.listener.names=CONTROLLER
listeners=OUTSIDE://:9092,INSIDE://:9096,CONTROLLER://:9094
advertised.listeners=OUTSIDE://127.0.0.1:$((55460 + id)),INSIDE://$name-$id:9096
listener.security.protocol.map=OUTSIDE:PLAINTEXT,INSIDE:PLAINTEXT,CONTROLLER:PLAINTEXT
inter.broker.listener.name=INSIDE
log.dirs=/var/lib/kafka/data
auto.create.topics.enable=false
default.replication.factor=3
min.insync.replicas=2
offsets.topic.replication.factor=3
offsets.topic.num.partitions=4
transaction.state.log.replication.factor=3
transaction.state.log.min.isr=2
CONF
  chmod 644 "$folder/$id"
  docker create --name "$name-$id" --network "$name" --memory 1g --cpus 2 --env KAFKA_HEAP_OPTS="-Xms256m -Xmx512m" \
    --publish "127.0.0.1:$((55460 + id)):9092" "$image" > /dev/null
  docker cp --quiet "$folder/$id" "$name-$id:/mnt/shared/config/server.properties"
  docker start "$name-$id" > /dev/null
done
for attempt in $(seq 60); do
  up=$(docker exec "$name-1" /opt/kafka/bin/kafka-broker-api-versions.sh --bootstrap-server "$name-1:9096" 2> /dev/null | grep -c "^$name" || true)
  [ "$up" = 3 ] && break
  [ "$attempt" = 60 ] && { docker logs --tail 20 "$name-1" >&2; exit 1; }
  sleep 1
done
export TEST_KAFKA_CLUSTER=$name TEST_KAFKA_CLUSTER_BROKERS=127.0.0.1:55461,127.0.0.1:55462,127.0.0.1:55463
if [ -n "$program" ]; then
  "$program" --ignored --nocapture
else
  export LD_LIBRARY_PATH=$PWD/framework/core-lib
  (cd framework && cargo test --locked -p ironwire-messaging --features kafka --test kafka_cluster -- --ignored --nocapture)
fi

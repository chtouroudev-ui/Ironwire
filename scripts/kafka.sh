#!/bin/bash
# A Kafka for the tests of framework/ironwire-messaging: a Docker container of its own,
# on 127.0.0.1 only, with a password and a certificate made at each start.
#
# Usage, from the repository root:
#   scripts/kafka.sh start     makes a new one, in the place of the last
#   scripts/kafka.sh remove    deletes the container and its data
# `start` writes what the tests need to framework/.kafka.env, which only you can read
# and git ignores. IRONWIRE_KAFKA_IMAGE changes the image. The ports are 55444, 55445 with
# TLS, and 55447 for a test that cuts the line: there, Kafka says that it is on 25446,
# where that test listens.

set -euo pipefail
name=ironwire-kafka
image=${IRONWIRE_KAFKA_IMAGE:-apache/kafka:4.4.0}
file=framework/.kafka.env

remove() {
  docker rm --force --volumes "$name" > /dev/null 2>&1 || true
  rm -rf "$file" "$file".*
}

certificates() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 7 -subj "/CN=ironwire test" \
    -keyout "$1/ca.key" -out "$1/ca.pem"
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=localhost" -keyout "$1/key.pem" -out "$1/request"
  openssl x509 -req -in "$1/request" -CA "$1/ca.pem" -CAkey "$1/ca.key" -CAcreateserial -days 7 -out "$1/cert.pem" \
    -extfile <(printf 'subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:false\n')
  cat "$1/key.pem" "$1/cert.pem" > "$1/server.pem"
}

case ${1:-} in
  start)
    remove
    umask 077
    mkdir "$file.data"
    certificates "$file.data" 2> /dev/null
    password=$(head -c 24 /dev/urandom | base64 | tr '+/' '-_' | tr -d '=')
    printf 'SCRAM-SHA-512=password=%s\n' "$password" > "$file.data/user"
    # The user `test` may do everything. `guest`, with the same password, cannot make a topic.
    # INSIDE has no password, and is only there within the container. Topics are not made by
    # themselves, so that the tests see who makes them.
    cat > "$file.data/server.properties" <<'CONF'
process.roles=broker,controller
node.id=1
controller.quorum.voters=1@localhost:9094
controller.listener.names=CONTROLLER
listeners=PLAIN://:9092,SECURE://:9093,CUT://:9095,INSIDE://localhost:9096,CONTROLLER://localhost:9094
advertised.listeners=PLAIN://127.0.0.1:55444,SECURE://localhost:55445,CUT://127.0.0.1:25446,INSIDE://localhost:9096
listener.security.protocol.map=PLAIN:SASL_PLAINTEXT,SECURE:SASL_SSL,CUT:SASL_PLAINTEXT,INSIDE:PLAINTEXT,CONTROLLER:PLAINTEXT
inter.broker.listener.name=INSIDE
authorizer.class.name=org.apache.kafka.metadata.authorizer.StandardAuthorizer
super.users=User:test;User:ANONYMOUS
sasl.enabled.mechanisms=SCRAM-SHA-512
listener.name.plain.scram-sha-512.sasl.jaas.config=org.apache.kafka.common.security.scram.ScramLoginModule required;
listener.name.secure.scram-sha-512.sasl.jaas.config=org.apache.kafka.common.security.scram.ScramLoginModule required;
listener.name.cut.scram-sha-512.sasl.jaas.config=org.apache.kafka.common.security.scram.ScramLoginModule required;
ssl.keystore.type=PEM
ssl.keystore.location=/etc/ironwire/server.pem
log.dirs=/var/lib/kafka/data
auto.create.topics.enable=false
offsets.topic.replication.factor=1
offsets.topic.num.partitions=4
transaction.state.log.replication.factor=1
transaction.state.log.min.isr=1
group.initial.rebalance.delay.ms=0
CONF
    docker create --name "$name" --user root --hostname "$name" --memory 1500m --env KAFKA_HEAP_OPTS="-Xms256m -Xmx768m" \
      --publish 127.0.0.1:55444:9092 --publish 127.0.0.1:55445:9093 --publish 127.0.0.1:55447:9095 "$image" \
      sh -c 'mkdir -p /mnt/shared/config && cp /etc/ironwire/server.properties /mnt/shared/config/ && chown -R appuser /etc/ironwire /mnt/shared /var/lib/kafka && exec su appuser -s /bin/bash -c /etc/kafka/docker/run' > /dev/null
    docker cp --quiet "$file.data" "$name:/etc/ironwire"
    docker start "$name" > /dev/null
    mv "$file.data/ca.pem" "$file.ca"
    rm -r "$file.data"
    tool() { docker exec --user appuser "$name" "/opt/kafka/bin/$1.sh" --bootstrap-server localhost:9096 "${@:2}" > /dev/null 2>&1; }
    user() { tool kafka-configs --alter --entity-type users --entity-name "$1" --add-config-file /etc/ironwire/user; }
    may() { tool kafka-acls --add --allow-principal User:guest --operation Read --operation Describe "$@"; }
    for _ in $(seq 30); do
      if user test && user guest && may --operation Write --topic '*' && may --group '*'; then
        {
          echo "TEST_KAFKA_BROKERS=127.0.0.1:55444"
          echo "TEST_KAFKA_TLS_BROKERS=localhost:55445"
          echo "TEST_KAFKA_PASSWORD=$password"
          echo "TEST_KAFKA_CA=$PWD/$file.ca"
        } > "$file"
        echo "$name is ready on 127.0.0.1:55444; what the tests need is in $file"
        exit
      fi
      sleep 1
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

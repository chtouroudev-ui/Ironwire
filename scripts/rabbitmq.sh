#!/bin/bash
# A RabbitMQ for the tests of framework/ironwire-messaging: a Docker container of its own,
# on 127.0.0.1 only, with a password and a certificate made at each start.
#
# Usage, from the repository root:
#   scripts/rabbitmq.sh start     makes a new one, in the place of the last
#   scripts/rabbitmq.sh remove    deletes the container and its data
# `start` writes what the tests need to framework/.rabbitmq.env, which only you can read
# and git ignores. IRONWIRE_RABBITMQ_IMAGE changes the image. The ports are 55442, and
# 55443 with TLS.

set -euo pipefail
name=ironwire-rabbitmq
image=${IRONWIRE_RABBITMQ_IMAGE:-rabbitmq:4.3-alpine}
file=framework/.rabbitmq.env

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
}

case ${1:-} in
  start)
    remove
    umask 077
    mkdir "$file.data"
    certificates "$file.data" 2> /dev/null
    password=$(head -c 24 /dev/urandom | base64 | tr '+/' '-_' | tr -d '=')
    # From a file, so that the password is in no command line.
    printf '%s\n' RABBITMQ_DEFAULT_USER=test "RABBITMQ_DEFAULT_PASS=$password" > "$file.new"
    # The limit is one that a test can reach.
    cat > "$file.data/90-test.conf" <<'CONF'
listeners.ssl.default = 5671
ssl_options.certfile = /etc/ironwire/cert.pem
ssl_options.keyfile = /etc/ironwire/key.pem
max_message_size = 1000000
CONF
    docker create --name "$name" --env-file "$file.new" --hostname "$name" --memory 1g \
      --publish 127.0.0.1:55442:5672 --publish 127.0.0.1:55443:5671 "$image" \
      sh -c 'chown -R rabbitmq /etc/ironwire && cp /etc/ironwire/90-test.conf /etc/rabbitmq/conf.d/ && chmod 644 /etc/rabbitmq/conf.d/90-test.conf && exec docker-entrypoint.sh rabbitmq-server' > /dev/null
    docker cp --quiet "$file.data" "$name:/etc/ironwire"
    docker start "$name" > /dev/null
    mv "$file.data/ca.pem" "$file.ca"
    rm -r "$file.new" "$file.data"
    # As its own user: whoever comes first makes the file with the secret of the node.
    for _ in $(seq 60); do
      if docker exec --user rabbitmq "$name" rabbitmq-diagnostics --quiet check_port_connectivity > /dev/null 2>&1; then
        printf 'TEST_RABBITMQ_URL=amqp://test:%s@127.0.0.1:55442/%%2f\n' "$password" > "$file"
        printf 'TEST_RABBITMQ_TLS_URL=amqps://test:%s@localhost:55443/%%2f\n' "$password" >> "$file"
        printf 'TEST_RABBITMQ_CA=%s\n' "$PWD/$file.ca" >> "$file"
        echo "$name is ready on 127.0.0.1:55442; its address is in $file"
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

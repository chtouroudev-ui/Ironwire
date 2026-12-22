#!/bin/bash
# The NATS server for the tests of framework/: copies the program out of the
# official image to framework/target/nats-server. Nothing keeps running.
#
# Usage, from the repository root, once: scripts/nats-server.sh
# IRONWIRE_NATS_IMAGE changes the image.

set -euo pipefail
image=${IRONWIRE_NATS_IMAGE:-nats:2.14-alpine}
mkdir -p framework/target
container=$(docker create --name "ironwire-nats-$$" "$image")
trap 'docker rm "$container" > /dev/null' EXIT
docker cp -q "$container:/usr/local/bin/nats-server" framework/target/nats-server
framework/target/nats-server --version

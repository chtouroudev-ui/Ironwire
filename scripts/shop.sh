#!/bin/bash
# Runs one of the two services of framework/examples/shop, on 127.0.0.1, with a
# database of its own on the server of scripts/postgres.sh.
#
# Usage, from the repository root, after scripts/postgres.sh start, and with a
# NATS server on port 4222:
#   scripts/shop.sh stock     on port 8082
#   scripts/shop.sh orders    on port 8081

set -euo pipefail
service=${1:-}
case $service in
  stock) port=8082 ;;
  orders) port=8081 ;;
  *)
    echo "usage: $0 stock | orders" >&2
    exit 2
    ;;
esac
# shellcheck source=/dev/null
. framework/.postgres.env
if ! docker exec ironwire-postgres psql -U ironwire -qtc "SELECT 1 FROM pg_database WHERE datname = 'shop_$service'" | grep -q 1; then
  docker exec ironwire-postgres psql -U ironwire -qc "CREATE DATABASE shop_$service"
fi
export DATABASE_URL="${TEST_DATABASE_URL%/*}/shop_$service" PORT=$port
export NATS_URL=${NATS_URL:-nats://127.0.0.1:4222} STOCK_URL=http://127.0.0.1:8082
cd framework
exec cargo run --release --locked -p shop --bin "$service"

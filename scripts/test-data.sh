#!/bin/bash
# Runs the tests of framework/ that need PostgreSQL or NATS, those of the checker of
# bench/crud/SPEC.md among them, then puts the sample application
# (framework/examples/crud) under load and checks every answer.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/test-data.sh [CLIENTS] [ROUNDS]
# Needs cargo and python3, and Docker for scripts/postgres.sh unless
# TEST_DATABASE_URL is the address of a server where the user can create databases:
# the tests make their own there, and delete them. NATS_SERVER can name a
# nats-server program; scripts/nats-server.sh gets one otherwise. Writes the output of the
# load test to bench/results/load-crud/.

set -euo pipefail
clients=${1:-64}
rounds=${2:-200}
out=bench/results/load-crud
mkdir -p "$out"

if [ -z "${TEST_DATABASE_URL:-}" ]; then
  scripts/postgres.sh start >&2
  # shellcheck source=/dev/null
  . framework/.postgres.env
  export TEST_DATABASE_URL
fi

if [ -z "${NATS_SERVER:-}" ] && [ ! -x framework/target/nats-server ]; then
  scripts/nats-server.sh >&2
fi

cd framework
cargo test --locked -p ironwire-security --features postgres --test postgres -- --include-ignored
cargo test --locked -p ironwire-data -p ironwire-messaging -p ironwire-saga -p crud -p shop -p bench-crud -- --include-ignored
cargo test --locked -p ironwire-telemetry --all-features -- --include-ignored
cargo test --locked -p ironwire-idempotency --all-features -- --include-ignored
cargo test --locked -p ironwire-audit --all-features -- --include-ignored
cargo test --locked -p ironwire-tenants --test data -- --include-ignored
cargo test --locked -p ironwire-mcp --all-features -- --include-ignored
cargo build --release --locked -p crud --bins --examples
cd ..
export LD_LIBRARY_PATH=framework/core-lib
{
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //')"
  echo "kernel: $(uname -r)"
  framework/target/release/examples/load_crud framework/target/release/crud "$clients" "$rounds" 2>&1
} | tee "$out/summary.txt"

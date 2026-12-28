#!/bin/bash
# Runs the tests of framework/ironwire-redis, ironwire-limits and ironwire-sse, and those of the sessions in Redis of
# ironwire-security, against a real Redis, in a container that it makes and deletes.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/test-redis.sh
# Needs cargo and Docker.

set -euo pipefail
trap 'scripts/redis.sh remove' EXIT
scripts/redis.sh start >&2
TEST_REDIS_URL=$(sed -n 's/^TEST_REDIS_URL=//p' framework/.redis.env)
export TEST_REDIS_URL
# In a subshell: the container is deleted from here.
(
  cd framework
  cargo test --locked -p ironwire-redis --features tls -- --include-ignored
  cargo test --locked -p ironwire-security --features redis --test redis -- --include-ignored
  cargo test --locked -p ironwire-limits --all-features -- --include-ignored
  cargo test --locked -p ironwire-sse --all-features -- --include-ignored
)

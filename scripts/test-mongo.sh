#!/bin/bash
# Runs the tests of framework/ironwire-mongo against a real MongoDB, in a container
# that it makes and deletes.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/test-mongo.sh
# Needs cargo, and Docker on Linux.

set -euo pipefail
trap 'scripts/mongo.sh remove' EXIT
scripts/mongo.sh start >&2
TEST_MONGODB_URL=$(sed -n 's/^TEST_MONGODB_URL=//p' framework/.mongo.env)
export TEST_MONGODB_URL
# In a subshell: the container is deleted from here.
(cd framework && cargo test --locked -p ironwire-mongo -- --include-ignored)

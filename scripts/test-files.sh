#!/bin/bash
# Runs the tests of framework/ironwire-files, on a disk and against a real store that speaks S3, in a container that
# it makes and deletes.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/test-files.sh
# Needs cargo and Docker.

set -euo pipefail
trap 'scripts/s3.sh remove' EXIT
scripts/s3.sh start >&2
set -a
. framework/.s3.env
set +a
# In a subshell: the container is deleted from here.
(cd framework && cargo test --locked -p ironwire-files -- --include-ignored)

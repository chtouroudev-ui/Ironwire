#!/bin/bash
# Tests framework/ironwire-grpc with a client that is not ours: grpcurl, which is Go. It takes the program out of
# its image, and runs no container.
#
# Usage, from the repository root, after scripts/build-core.sh: scripts/test-grpc.sh

set -euo pipefail
# v1.9.3
image=fullstorydev/grpcurl@sha256:085e183ca334eb4e81ca81ee12cbb2b2737505d1d77f5e33dabc5d066593d998
folder=$(mktemp -d)
container=$(docker create "$image")
trap 'docker rm "$container" > /dev/null; rm -rf "$folder"' EXIT
docker cp -q "$container:/bin/grpcurl" "$folder/grpcurl"
cd framework
GRPCURL="$folder/grpcurl" LD_LIBRARY_PATH="$PWD/core-lib" cargo test --locked -p ironwire-grpc --all-features --test calls -- --include-ignored

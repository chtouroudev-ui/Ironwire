#!/bin/bash
# Runs the sign-in of framework/ironwire-security against a real Keycloak, in a
# container that it makes and deletes.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/test-keycloak.sh
# Needs cargo, curl, and Docker on Linux.

set -euo pipefail
trap 'scripts/keycloak.sh remove' EXIT
scripts/keycloak.sh start >&2
set -a
# shellcheck source=/dev/null
. framework/.keycloak.env
set +a
# In a subshell: the container is deleted from here.
(cd framework && cargo test --locked -p ironwire-security --test keycloak -- --include-ignored)

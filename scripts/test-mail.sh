#!/bin/bash
# Runs the tests of framework/ironwire-mail against real mail servers, in containers that
# it makes and deletes.
#
# Usage, from the repository root:
#   scripts/test-mail.sh
# Needs cargo, curl, openssl and Docker.

set -euo pipefail
trap 'scripts/mail.sh remove' EXIT
scripts/mail.sh start >&2
set -a
. framework/.mail.env
set +a
# In a subshell: the containers are deleted from here.
(cd framework && cargo test --locked -p ironwire-mail -- --include-ignored)

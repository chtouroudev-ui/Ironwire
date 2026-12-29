#!/bin/bash
# Runs the tests of framework/examples/recipes, the examples to copy from, and of examples/expenses, and compiles the code in
# llms.txt and framework/starter/AGENTS.md; then those of ironwire-tenants, which need the same servers. They are containers that this
# makes and deletes, on 127.0.0.1 only: PostgreSQL, Redis, MongoDB, OpenLDAP and OpenSearch.
#
# Usage, from the repository root, after scripts/fetch-core.sh: scripts/test-recipes.sh
# Needs cargo and Docker. TEST_DATABASE_URL can be a PostgreSQL that is there, whose user can
# create databases. It takes up to 2 GB of memory.

set -euo pipefail
made=()
remove() {
  for it in "${made[@]}"; do "scripts/$it.sh" remove; done
}
trap remove EXIT

services=(redis mongo ldap search)
[ -n "${TEST_DATABASE_URL:-}" ] || services+=(postgres)
for it in "${services[@]}"; do
  made+=("$it")
  "scripts/$it.sh" start >&2 &
done
# One that fails has said why, and its test fails too.
wait

for it in "${services[@]}"; do
  # Not with `source`: an address can have a `&`.
  while IFS= read -r line; do
    [[ $line != TEST_* ]] || export "${line?}"
  done < "framework/.$it.env"
done
[ -x framework/target/nats-server ] || scripts/nats-server.sh >&2

# In a subshell: the containers are deleted from here.
(cd framework && cargo test --locked --no-fail-fast -p recipes -p expenses -- --include-ignored &&
  cargo test --locked --no-fail-fast -p ironwire-tenants --all-features -- --include-ignored)

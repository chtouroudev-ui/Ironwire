#!/usr/bin/env bash
# Flags match arms that bind everything by accident.
#
# In a Rattle (and Rust) `match`, an arm whose pattern is a lone lowercase
# name, such as `limit =>`, is a new variable that matches every value; a
# typo in a constant's name has the same effect. Rattle prints no warning
# for it, not even when arms after it can never be reached. This script
# lists such arms in Ironwire's code and fails unless the line says, with a
# `// catch-all:` comment, that the arm is meant to match everything.
#
# Usage, from the repository root: scripts/check_patterns.sh
set -euo pipefail
found=$(grep -rnE '^\s*(\|\s*)?[a-z][a-z0-9_]*\s*(if .*)?=>' --include='*.rt' crates server ffi oneconn bench/rattle \
  | grep -v '// catch-all:' || true)
if [ -n "$found" ]; then
  echo "match arms that bind everything, without a '// catch-all:' comment:"
  echo "$found"
  exit 1
fi
echo "no accidental catch-all arms"

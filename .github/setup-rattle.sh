#!/bin/bash
# The same checked compiler for the proofs and the framework tests.
set -euo pipefail
V="2026.12.17"
# The SHA-256 of build/rattle, equal to our bootstrap's at 3237c14.
RATTLE_COMPILER_SHA256=f33002fbf311d44a0c1d4df229dbcbed5bdb06e401a992fb12f615fdc35747e0
cd "$RUNNER_TEMP"
curl -fsSO https://dist.segments.rs/$V/SHA256SUMS
curl -fsSO https://dist.segments.rs/$V/rattle-$V-x86_64-linux.tar.gz
grep " rattle-$V-x86_64-linux.tar.gz$" SHA256SUMS | sha256sum -c
mkdir rattle && tar -xzf rattle-$V-x86_64-linux.tar.gz -C rattle --strip-components=1
(cd rattle && sha256sum -c --quiet SHA256SUMS)
echo "$RATTLE_COMPILER_SHA256  rattle/src/rattle/build/rattle" | sha256sum -c
rm rattle-$V-x86_64-linux.tar.gz
echo "common --override_module=rattle=$RUNNER_TEMP/rattle/src/rattle" > "$GITHUB_WORKSPACE/user.bazelrc"

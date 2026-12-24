#!/usr/bin/env bash
# Writes the public items of each crate of framework/ to framework/api/<crate>.txt, with all
# features on. Commit what it writes: CI runs it too, and fails when that differs.
# docs/stability.md says what the files promise. Needs the core (scripts/fetch-core.sh).
set -euo pipefail
cd "$(dirname "$0")/../framework"
target=${CARGO_TARGET_DIR:-$PWD/target}/api
# rustdoc makes no file for a crate that is gone, and leaves the old one.
rm -rf "$target/doc" api
mkdir -p api
# A link in the documents that leads nowhere is an error too.
RUSTDOCFLAGS="-Zunstable-options --output-format json -D warnings" \
    cargo doc --locked --workspace --all-features --no-deps --lib --target-dir "$target"
cargo build --locked --manifest-path ../scripts/api/Cargo.toml --target-dir "$target/tool"
for json in "$target"/doc/ironwire_*.json; do
    name=$(basename "$json" .json)
    "$target/tool/debug/api" "$json" > "api/${name//_/-}.txt"
done

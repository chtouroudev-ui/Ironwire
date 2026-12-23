#!/bin/bash
# Puts a prebuilt libironwire_core.so, with native.tsv and calls.tsv, in
# framework/core-lib/, so that cargo needs neither Bazel nor Rattle. It is
# what scripts/build-core.sh makes, built from the release's tag and
# attached to the release; the file is checked by its SHA-256 below.
#
# The library has to come from the same ffi/src/lib.rt as the Rust code:
# ironwire-core compares the two at its first call and refuses a mismatch.
# So after a change to ffi/src/lib.rt since the release, build the core with
# scripts/build-core.sh instead.
#
# Usage, from the repository root: scripts/fetch-core.sh
# Needs curl, sha256sum and tar. Linux x86-64 with glibc 2.34 or later.

set -euo pipefail
version=0.13.0
sha256=c90ddf3f3bc4de422b51031c2aea975138128d09a2b131be335264b38453ac67
name=ironwire-core-$version-x86_64-linux.tar.gz
url=https://github.com/chtouroudev-ui/Ironwire/releases/download/v$version/$name

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) ;;
  *) echo "the prebuilt core is for Linux x86-64 only; build it with scripts/build-core.sh" >&2; exit 1 ;;
esac

# Refuse early, rather than at the first call, when this checkout's
# interface is not the release's.
if git rev-parse -q --verify "refs/tags/v$version" >/dev/null 2>&1 \
  && ! git diff --quiet "v$version" -- ffi/src/lib.rt; then
  echo "ffi/src/lib.rt changed since v$version, so its prebuilt core would be refused: run scripts/build-core.sh" >&2
  exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -fsSL -o "$work/$name" "$url"
echo "$sha256  $work/$name" | sha256sum -c --quiet
mkdir -p "$work/out"
tar -xzf "$work/$name" -C "$work/out" --no-same-owner core-lib/libironwire_core.so core-lib/native.tsv core-lib/calls.tsv

out=framework/core-lib
mkdir -p "$out"
# A new file each time, since a running program may have the old one mapped.
rm -f "$out/libironwire_core.so"
install -m 755 "$work/out/core-lib/libironwire_core.so" "$out/libironwire_core.so"
install -m 644 "$work/out/core-lib/native.tsv" "$work/out/core-lib/calls.tsv" "$out/"
echo "$out/libironwire_core.so: $(wc -c < "$out/libironwire_core.so") bytes, from v$version"

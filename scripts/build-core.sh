#!/bin/bash
# Builds libironwire_core.so (ffi/) and copies it to framework/core-lib/,
# which git ignores, so that cargo needs no Bazel. Beside it goes native.tsv,
# what the parser answers in native Rattle for every prefix of corpus/heads,
# which the tests of framework/ compare with.
#
# Usage, from the repository root: scripts/build-core.sh
# Needs bazel, with user.bazelrc set up.

set -euo pipefail
out=framework/core-lib
mkdir -p "$out"

bazel build -c opt //ffi:joined //ffi/native
library=$(bazel cquery -c opt --output=files //ffi:joined 2>/dev/null | head -1)
native=$(realpath "$(bazel cquery -c opt --output=files //ffi/native 2>/dev/null | head -1)")

# A new file each time, since a running program may have the old one mapped.
rm -f "$out/libironwire_core.so"
install -m 755 "$library" "$out/libironwire_core.so"
(cd corpus/heads && "$native" valid/*.bin invalid/*.bin) > "$out/native.tsv"
echo "$out/libironwire_core.so: $(wc -c < "$out/libironwire_core.so") bytes"
echo "$out/native.tsv: $(wc -l < "$out/native.tsv") answers"

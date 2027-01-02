#!/bin/bash
# The numbers of docs/study-h2-crate.md: our HPACK decoder next to that of the crate `h2`, and what
# part of a request over HTTP/2 is the work of `h2`.
#
# Our decoder is timed as Rust, the code of the crates without its contracts (rattle_to_rust.py), so
# this compares how the two work, and says nothing about the compiler of Rattle.
#
# Usage, from the repository root, after scripts/fetch-core.sh: bench/h2/run.sh
# Needs cargo, python3, curl and valgrind. Takes some minutes, most of them to build.

set -euo pipefail
here=$PWD/bench/h2
version=0.4.21
work=${WORK:-$(mktemp -d)}
[ -n "${WORK:-}" ] || trap 'rm -rf "$work"' EXIT
mkdir -p "$work"

echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo "commit: $(git describe --always --dirty)"
echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //'), $(nproc) threads"

# The HPACK of `h2` is private, so the program is built inside a copy of it.
rm -rf "$work/h2-$version"
curl -fsSL "https://static.crates.io/crates/h2/h2-$version.crate" -o "$work/h2.crate"
locked=$(grep -A3 '^name = "h2"$' framework/Cargo.lock | sed -n 's/^checksum = "\(.*\)"/\1/p')
echo "$locked  $work/h2.crate" | sha256sum -c --quiet
tar -xzf "$work/h2.crate" -C "$work"
copy=$work/h2-$version
python3 "$here/rattle_to_rust.py" crates "$copy/src/ours"
cp "$here/hpack.rs" "$copy/examples/hpack.rs"
printf '\n[[example]]\nname = "hpack"\npath = "examples/hpack.rs"\n' >> "$copy/Cargo.toml"
sed -i 's/^mod hpack;/pub mod hpack;\npub mod ours;/' "$copy/src/lib.rs"
sed -i 's/^pub(crate) mod header;/pub mod header;/' "$copy/src/hpack/mod.rs"
(cd "$copy" && RUSTFLAGS=--cap-lints=allow cargo build --release -q --example hpack) >&2
echo "== HPACK, three times"
for _ in 1 2 3; do "$copy/target/release/examples/hpack"; done

echo "== Instructions of the server for each GET / over TLS, in user space"
(cd framework && CARGO_TARGET_DIR=$work/target CARGO_PROFILE_RELEASE_DEBUG=1 \
  cargo build --release --locked -q -p ironwire-web --features http2 --example demo --example load_tls) >&2
examples=$work/target/release/examples
"$examples/load_tls" certificate "$work"
# A server for each number of requests, all at once: instructions do not depend on the load.
serve() {
  env PORT="$3" ACCESS_LOG=false MAX_CONNECTIONS_PER_ADDRESS=0 TLS_CERT_FILE="$work/cert" TLS_KEY_FILE="$work/key" \
    valgrind --tool=callgrind --callgrind-out-file="$work/$1.$2" "$examples/demo" > "$work/log.$3" 2>&1 &
  local pid=$!
  for _ in $(seq 60); do
    if grep -q listening "$work/log.$3"; then break; fi
    sleep 0.5
  done
  "$examples/load_tls" "$1" "127.0.0.1:$3" "$work" keep 4 "$2" > /dev/null
  kill -INT "$pid"
  wait "$pid" || true
}
serve https 4000 18231 & serve https 12000 18232 & serve h2 4000 18233 & serve h2 12000 18234 &
wait
for protocol in https h2; do
  echo "$protocol"
  python3 "$here/share.py" "$work/$protocol.4000" "$work/$protocol.12000" 8000
done

#!/bin/bash
# Gives all that reads bytes from outside in framework/ bytes that nobody would send: the targets of
# framework/fuzz, with libFuzzer.
#
# Usage, from the repository root, after scripts/build-core.sh or scripts/fetch-core.sh:
#   scripts/fuzz-framework.sh run SECONDS [TARGET...]   each target for that long, at the same time
#   scripts/fuzz-framework.sh check [TARGET...]         only the inputs that are kept, once
#   scripts/fuzz-framework.sh tidy                      keeps only the inputs that add something
# Needs cargo, python3, and `cargo install cargo-fuzz --version 0.13.2 --locked`. The inputs are in
# framework/fuzz/corpus.tar.xz, which `run` unpacks and adds to, and `tidy` packs again. Prints a line for
# each target, and exits with status 1 if one has found something: the input is then in
# framework/fuzz/artifacts, and
#   (cd framework && LD_LIBRARY_PATH=$PWD/core-lib cargo fuzz run TARGET INPUT)
# shows it. FUZZ_JOBS (1) is how many processes each target gets.

set -euo pipefail
cd "$(dirname "$0")/../framework"
export LD_LIBRARY_PATH=$PWD/core-lib
what=${1:-}
jobs=${FUZZ_JOBS:-1}
seconds=0
case "$what" in
  run) seconds=${2:?how many seconds}; shift 2 ;;
  check) shift ;;
  tidy) [ $# = 1 ] || { echo "tidy takes all targets" >&2; exit 2; }; shift ;;
  *) echo "usage: $0 run SECONDS [TARGET...] | check [TARGET...] | tidy" >&2; exit 2 ;;
esac
targets=("$@")
[ ${#targets[@]} -gt 0 ] || targets=(http1 http2 http3 params cookies websocket graphql settings forms)

# Without the sanitizer for addresses: the code is Rust without `unsafe`, and the proven core cannot
# be watched by it. The checks of a debug build are on.
cargo fuzz build -s none >&2
host=$(rustc -vV | sed -n 's/^host: //p')
if [ ! -d fuzz/corpus ]; then
  [ ! -f fuzz/corpus.tar.xz ] || tar -xJf fuzz/corpus.tar.xz -C fuzz
  python3 fuzz/seeds.py
fi
folder=${CARGO_TARGET_DIR:-fuzz/target}/$host/release
logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT

one() {
  local target=$1 mine=$logs/$1.corpus words=()
  mkdir -p "$mine" "fuzz/artifacts/$target"
  [ ! -f "fuzz/words/$target" ] || words=("-dict=fuzz/words/$target")
  # A hundred seconds without an answer, or 2 GB, is a finding too.
  local limits=(-timeout=100 -rss_limit_mb=2048 -max_len=16384 "-artifact_prefix=fuzz/artifacts/$target/")
  case "$what" in
    check) "$folder/$target" "${limits[@]}" -runs=0 "fuzz/corpus/$target" ;;
    tidy)
      "$folder/$target" "${limits[@]}" -merge=1 "$mine" "fuzz/corpus/$target" &&
        find "fuzz/corpus/$target" -type f -delete && cp "$mine"/* "fuzz/corpus/$target/"
      ;;
    run)
      # Several processes learn from each other through the folder.
      local all=() status=0
      for _ in $(seq "$jobs"); do
        "$folder/$target" "${limits[@]}" "${words[@]}" -max_total_time="$seconds" -reload=10 -print_final_stats=1 \
          "fuzz/corpus/$target" &
        all+=($!)
      done
      for process in "${all[@]}"; do wait "$process" || status=1; done
      return $status
      ;;
  esac
}

declare -A processes
for target in "${targets[@]}"; do
  one "$target" > "$logs/$target" 2>&1 &
  processes[$target]=$!
done
status=0
for target in "${targets[@]}"; do
  if wait "${processes[$target]}"; then found=nothing; else found="SOMETHING, see below" status=1; fi
  tried=$(awk '/number_of_executed_units/ {it += $2} END {print it + 0}' "$logs/$target")
  covered=$(grep -o "cov: [0-9]*" "$logs/$target" | tail -1 || true)
  echo "$target: $tried inputs tried, ${covered:-cov: ?}, $(find "fuzz/corpus/$target" -type f | wc -l) in the corpus, found $found"
  [ "$found" = nothing ] || grep -vE "^#[0-9]|^NEW|DEDICT|^INFO" "$logs/$target" | tail -40
done
if [ "$what" = tidy ] && [ $status = 0 ]; then
  tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=2026-01-01 -cJf fuzz/corpus.tar.xz -C fuzz corpus
fi
exit $status

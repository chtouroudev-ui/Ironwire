#!/bin/bash
# What a call to parse_head costs through libironwire_core.so from Rust,
# against the same call in native Rattle and against httparse, on
# corpus/heads. It runs scripts/bench.sh head, then the library:
#   core:  the 120 heads, as bench.sh runs them
#   empty: as many calls with an empty slice, so almost only the crossing
#   core-threads-N: `core` on N threads at once
# The two sides take turns, three times, since the machine's speed drifts.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/bench-core.sh [ROUNDS]
# Needs what bench.sh needs. Writes to bench/results/core/.

set -euo pipefail
rounds=${1:-20000}
out=bench/results/core
mkdir -p "$out"
rm -f "$out"/*
(cd framework && cargo build --release --locked -q --example bench) >&2
bench=framework/target/release/examples/bench
files=(corpus/heads/valid/*.bin corpus/heads/invalid/*.bin)

for turn in 1 2 3; do
  scripts/bench.sh "$rounds" head > /dev/null
  for name in rattle httparse; do cp "bench/results/head/$name.txt" "$out/$name-$turn.txt"; done
  for mode in head empty; do
    name=$mode; [ "$mode" = head ] && name=core
    "$bench" "$rounds" "$mode" "${files[@]}" > "$out/$name-$turn.txt"
  done
done
for count in 1 4 12; do
  "$bench" "$rounds" threads "$count" "${files[@]}" > "$out/core-threads-$count.txt"
done
cp bench/results/head/machine.txt "$out/machine.txt"

# The same checksum means the same answers, up to a collision.
if [ "$(tail -1 "$out/rattle-1.txt")" != "$(tail -1 "$out/core-1.txt")" ]; then
  echo "native Rattle and the library disagree" >&2
  exit 1
fi

{
  cat "$out/machine.txt"
  for name in rattle core empty httparse; do
    for turn in 1 2 3; do
      grep -v checksum "$out/$name-$turn.txt" | sort -n | awk -v name="$name $turn" -v calls="${#files[@]}" '
        { t[NR] = $1 }
        END { printf "%-12s median %7.1f ns/call  p99 %7.1f ns/call\n", name,
              t[int((NR + 1) / 2)] / calls, t[int(NR * 0.99)] / calls }'
    done
  done
  for count in 1 4 12; do
    awk -v count="$count" -v calls="${#files[@]}" '
      { sum += $1 }
      END { printf "%2d threads   mean %9.1f ns/call on each thread\n", count, sum / NR / calls }' "$out/core-threads-$count.txt"
  done
} | tee "$out/summary.txt"

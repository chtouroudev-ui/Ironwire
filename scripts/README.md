# scripts

- `gen_corpus.py`: writes `corpus/` and the tests generated from it. Run
  from the repository root: `python3 scripts/gen_corpus.py`.
- `gen_heads.py`: writes `corpus/heads/` and the tests generated from it.
- `gen_chunked.py`: writes `corpus/chunked/`, chunked bodies for the benchmark.
- `gen_routes.py`: writes `corpus/routes/`, a route table and requests for the benchmark.
- `bench.sh [ROUNDS] [line|head|chunked|route]`: benchmarks the proven
  crates against httparse and matchit; see `docs/benchmarks.md`. Needs
  bazel, cargo and awk.
- `load.sh [CONNECTIONS] [REQUESTS]`: runs the experimental server under
  load and checks its answers; see `docs/benchmarks.md`.

Planned: `check-all.sh` (build, proofs, tests).

## check_patterns.sh

Lists `match` arms whose pattern is a lone lowercase name, which binds
every value, and fails unless the line says `// catch-all:`. See
`docs/trust.md`, known Rattle limitations.

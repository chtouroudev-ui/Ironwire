# scripts

- `gen_corpus.py`: writes `corpus/` and the tests generated from it. Run
  from the repository root: `python3 scripts/gen_corpus.py`.

- `gen_heads.py`: writes `corpus/heads/` and the tests generated from it.
- `gen_chunked.py`: writes `corpus/chunked/`, chunked bodies for the benchmark.
- `gen_routes.py`: writes `corpus/routes/`, a route table and requests for the benchmark.
- `bench.sh [ROUNDS] [line|head]`: benchmarks the Rattle parsers against
  httparse on `corpus/` (line) or `corpus/heads/` (head); see
  `docs/benchmarks.md`. Needs bazel, cargo and awk.

Planned: `check-all.sh` (build, proofs, tests).

# scripts

- `gen_corpus.py`: writes `corpus/` and the tests generated from it. Run
  from the repository root: `python3 scripts/gen_corpus.py`.

- `bench.sh [ROUNDS]`: benchmarks the Rattle parser against httparse on
  `corpus/` (see `docs/benchmarks.md`). Needs bazel, cargo and awk.

Planned: `check-all.sh` (build, proofs, tests).

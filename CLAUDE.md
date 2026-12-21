# Notes for AI coding assistants

Follow every rule in [CONTRIBUTING.md](CONTRIBUTING.md). The most important:

- Never write that something is proven unless `bazel build` has checked it.
- Never invent Rattle syntax or APIs; use the official guide and examples.
- Proven code in `crates/`, comparison code in `bench/`, never mixed.
- Update the README "What is proven" table and `docs/trust.md` whenever the
  trust boundary changes.
- Everything in this repository is written in English.

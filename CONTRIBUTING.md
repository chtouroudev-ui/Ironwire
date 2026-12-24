# Contributing to Ironwire

Thanks for your interest. Ironwire is a research project; contributions are
welcome as long as they respect the rules below, which exist to keep every
claim in this repository honest.

## Ground rules

1. **Never claim a function is proven unless `bazel build` has checked it.**
   No admitted proofs and no added axioms in anything described as proven.
2. **No FFI and no unproven `unsafe` in proven crates.** Rattle's
   no-undefined-behaviour guarantee does not hold across foreign code.
3. **Do not invent Rattle syntax or APIs.** Start from Rattle's official
   guide, the examples in the Rattle repository, and the skills it ships for
   AI models. If something is not documented there, ask in an issue.
4. **Proven code goes in `crates/`, comparison code goes in `bench/`.** They
   never mix, and nothing in `crates/` depends on `bench/`.
5. **Every benchmark result comes from a versioned script.** Publish raw
   numbers with any summary, including unfavourable ones.
6. **Keep the trust boundary up to date.** Any change to what is proven,
   tested or assumed updates the README table and `docs/trust.md` in the
   same pull request.
   The README table stays short, one row for each part; the detail goes to
   `docs/trust.md`, and a module of the framework to the table in
   `framework/README.md`. A change in `ffi/` or `framework/ironwire-core`
   also checks the rules in `ffi/README.md`.
7. **A module of the framework comes with what a newcomer copies**, in the same
   pull request: a small, whole, tested application in
   `framework/examples/recipes`, and its line in the `README.md` there and in
   `llms.txt`. What does not exist any more, or exists now, changes in
   `framework/starter/AGENTS.md` too. Many applications are written by a
   language model, which has nothing but these files.
8. **English only** in code, comments, docs, issues and commit messages.

## Workflow

1. Open an issue first for anything larger than a typo, especially changes to
   a specification.
2. Work on a branch and open a pull request against `main`.
3. Before submitting, run the full check once it exists
   (`scripts/check-all.sh`: build, proofs, tests).
4. In the pull request, state which properties your change proves, which it
   only tests, and which it assumes.
5. If you change a contract, a `specs/Allows.antt` table or a build rule,
   write the cards again after the build and the tests
   (`scripts/cards.py --bin bazel-bin`); `--check` fails when one is out of
   date.

## Specifications

Specification changes deserve extra care: a wrong spec makes proven code
wrong. Keep specs short, cite the RFC section you rely on, add examples to
`corpus/`, and explain each choice in the matching `docs/spec-*.md`.

## Rattle versions

Rattle is pinned to a specific commit. Upgrading it is its own pull request,
with a note on what changed and confirmation that every proof still passes.

## License

By contributing, you agree that your contributions are licensed under the
Apache License, Version 2.0, as described in [LICENSE](LICENSE).

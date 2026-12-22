# Architecture

This document describes how the repository is organised and why. It
describes the intended layout; most directories are still empty.

## Principles

- **Proven code and unproven code never mix.** Proven Rattle crates live in
  `crates/`. Comparison implementations (Rust, later maybe Go or Java) live in
  `bench/`. Nothing in `crates/` depends on `bench/`.
- **One crate per building block.** Each crate has the same layout: code,
  specification, proofs, tests.
- **Specifications are the contract.** A crate's guarantees are exactly what
  its `specs/` say, no more. They are kept short and readable.
- **No foreign code in proven crates.** Rattle's no-undefined-behaviour
  guarantee only holds without FFI, so proven crates do not use it.
- **In-memory first.** Every crate works on byte buffers. Network I/O lives
  in `server/`, a separate, clearly marked unproven layer that only calls
  the crates.
- **Foreign code stays outside `crates/`.** `ffi/` exports proven code
  through a C interface, and `framework/` calls it from Rust. They depend on
  the crates, never the other way round, and neither is proven.

## Layout

```
ironwire/
├── README.md
├── ROADMAP.md
├── CONTRIBUTING.md
├── LICENSE                  # Apache-2.0
├── NOTICE                   # Rattle attribution (Anthropic)
├── MODULE.bazel             # depends on @rattle (tested commit noted inside)
├── .bazelversion            # Bazel 9.3.1, same as Rattle
├── .bazelrc                 # imports user.bazelrc
├── user.bazelrc.example     # where your Rattle checkout is
├── crates/
│   ├── request_line/        # milestone 1: the request line
│   ├── headers/             # milestone 2: header fields
│   ├── request/             # milestone 2: the whole request head
│   └── body/                # phase 3: the request body
│       ├── BUILD.bazel      # rattle_library + tests
│       ├── src/lib.rt       # the parser
│       ├── specs/Lib.antt   # what a valid request line is
│       ├── proofs/
│       │   ├── Invariants.antt   # loop invariants
│       │   └── Lib.antt          # proofs the default tactic cannot close
│       └── tests/           # valid, invalid and edge cases
├── corpus/                  # inputs shared by tests and benchmarks
│   ├── valid/
│   └── invalid/
├── server/                  # phase 5: experimental server, UNPROVEN I/O layer
├── ffi/                     # the crates as a shared library, UNPROVEN glue
├── framework/               # Rust that calls that library, UNPROVEN
│   └── ironwire-core/       # the safe wrapper, its tests and load test
├── bench/
│   ├── rattle/              # Rattle measurement binary
│   └── rust/                # same measurement with httparse
├── docs/
│   ├── architecture.md      # this file
│   ├── setup.md             # install and build Rattle
│   ├── spec-request-line.md # the spec explained in plain English
│   ├── trust.md             # what is proven, tested, assumed
│   └── benchmarks.md        # method and raw results
├── scripts/
│   ├── bench.sh
│   └── check-all.sh         # build + proofs + tests
└── .github/workflows/       # CI (see "Continuous integration")
```

Directories for later phases (`router/`, `json/`, `validation/`, ...) are
created only when their phase starts.

## Anatomy of a crate

A Rattle crate is a Bazel target declared with `rattle_library`. Building it
compiles the code **and** checks every proof; a crate whose proofs fail does
not build.

| Path | Role | Executed? |
|---|---|---|
| `src/lib.rt` | Rattle code, with `requires` / `ensures` contracts on public functions | Yes |
| `specs/*.antt` | Mathematical definitions in AnTT that contracts refer to | No |
| `proofs/Invariants.antt` | Loop invariants and termination measures | No |
| `proofs/Lib.antt` | Proof goals the default tactic does not close on its own | No |
| `tests/` | Ordinary tests over `corpus/` | Yes |

For syntax, always start from Rattle's official guide and the examples in the
Rattle repository. Do not guess syntax or APIs.

## Dependencies

- **Rattle** is an external Bazel module. Its rules need a local checkout
  with a built compiler, so `user.bazelrc` points Bazel at it with
  `--override_module`. `MODULE.bazel` records the Rattle commit that Ironwire
  is tested with. Upgrades are deliberate, in their own pull request.
- **Target platform**: x86-64 Linux only (AVX2, no glibc), as required by
  Rattle.

## Continuous integration

Building the Rattle compiler needs 32 GiB of RAM and several hours, which free
GitHub Actions runners do not offer. The options are to build the toolchain
once and cache it in a Docker image, or to run CI on a self-hosted runner.
The choice is made in phase 0; until then there is no CI.

# Trust boundary

This document states exactly what Ironwire guarantees, what is only tested,
and what is assumed. It is updated with every module. If this file and the
README disagree, treat the weaker claim as true and open an issue.

## Current state

Only the three pieces of `request_line` (method, target, version) exist,
not yet the function that assembles them. `bazel build
//crates/request_line` checks its proofs with no admitted proof and no
added axiom.

## Per-module status

| Module | Proven | Only tested | Assumed |
|---|---|---|---|
| `request_line` | `is_tchar`, `parse_method`, `is_target_byte`, `parse_target`, `against` and `parse_version` are total (always terminate, never panic) and return exactly the matching function of `specs` | 43 example inputs in `src/tests.rt` | the spec matches RFC 9112 sections 2.2, 2.3 and 3, and RFC 9110 section 5.6.2 (see `docs/spec-request-line.md`) |

Not proven yet for `request_line`: that an `Invalid` piece stays invalid
whatever bytes follow, the assembly of the full line, and the length limit.

## What a Rattle proof gives (when it exists)

According to Rattle's documentation, a verified Rattle program without
foreign code (FFI) has no undefined behaviour, and the proven backend carries
the proof down to the x86-64 binary. Contracts (`requires` / `ensures`) are
checked against specifications written in AnTT.

## What is assumed, always

These hold for every module and are outside what any Ironwire proof covers:

- **The Rattle front end** (source to MIR) is trusted, not proven.
- **Rattle itself** is a research preview: not maintained, not security
  audited, with known holes.
- **The x86-64 Linux model** used by Rattle is assumed to match the real
  machine and kernel.
- **The specification is right.** A proof shows the code matches the spec;
  it does not show the spec matches the RFC or your intent.

## What is not covered, always

- Stack or heap exhaustion is not ruled out.
- Timing: there is no constant-time guarantee.
- Performance is measured, never proven.
- Anything in `bench/`, and any future network layer, is unproven code.

## Rules for this file

- A property moves to "Proven" only when `bazel build` checks it with no
  admitted proof and no added axiom.
- Every "Assumed" entry names what would have to fail for the guarantee to
  break.

# Setup

> Draft. Exact commands will be added once the toolchain has been built and
> tested for this project (phase 0). Follow Rattle's own README for now.

## Requirements

- x86-64 Linux with AVX2. Check with `grep -o avx2 /proc/cpuinfo | head -1`.
- Using Rattle: 16 GiB RAM and about 10 GiB of disk.
- Building the Rattle compiler from source: 32 GiB RAM, roughly 4 to 6 hours
  on 12 cores.
- Running Rattle's full test suite (not needed for Ironwire): about 100 GiB
  of disk.
- [Bazelisk](https://github.com/bazelbuild/bazelisk) installed as `bazel`.

A GPU is not used.

## Steps (outline)

1. Build the Rattle toolchain following
   [Rattle's README](https://github.com/anthropics/rattle).
2. Check that an external Bazel module can depend on `@rattle` and prove a
   small crate (Rattle's `tests/outside` example shows the pattern).
3. Build Ironwire with `bazel build //...`.

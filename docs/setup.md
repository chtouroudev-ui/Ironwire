# Setup

These steps were tested on Ubuntu (x86-64, 12 cores, 30 GiB RAM) with
anthropics/rattle at commit `3237c1496bb7566637d2bacf51c67d8c984d4e56`.
The toolchain was built inside an `ubuntu:24.04` Docker container, so nothing
had to be installed on the host besides Docker.

## Requirements

- x86-64 Linux with AVX2. Check with `grep -o avx2 /proc/cpuinfo | head -1`.
- Using Rattle: 16 GiB RAM and about 10 GiB of disk.
- Building the Rattle compiler from source: 32 GiB RAM recommended, 4 to 6
  hours on 12 cores according to Rattle's README (2 h 15 min on our machine,
  with 30 GiB RAM).
- Running Rattle's full test suite (not needed for Ironwire): about 100 GiB
  of disk.
- `gcc`, `git`, `curl`, Bash 4.4+, GNU coreutils 8.31+, rustup, and
  [Bazelisk](https://github.com/bazelbuild/bazelisk) installed as `bazel`.

A GPU is not used.

## 1. Build the Rattle toolchain

```sh
git clone https://github.com/anthropics/rattle.git
cd rattle
git checkout 3237c1496bb7566637d2bacf51c67d8c984d4e56
(cd antt && rustup toolchain install && rustup target add x86_64-unknown-linux-musl)
cd rattle && ./bootstrap.sh
```

A successful run ends with "Stages 4 and 5 are equal" and leaves the compiler
in `rattle/rattle/build/rattle`. It can stay silent for an hour.

## 2. Point Ironwire at Rattle

```sh
cp user.bazelrc.example user.bazelrc
# edit user.bazelrc: the path is your checkout's rattle/rattle folder
```

`user.bazelrc` is ignored by git because the path differs on each machine.

## 3. Build

```sh
bazel build //crates/request_line
```

The first build also checks Rattle's logic and standard library, which took
about 4 minutes on 12 cores. Later builds reuse Bazel's cache.

Do not share Bazel's or AnTT's cache with people or jobs you do not trust:
Rattle trusts its cache (see Rattle's README, "Security considerations").

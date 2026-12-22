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

### Or: a prebuilt toolchain, checked against the bootstrap

[segments.rs](https://segments.rs/install), an unofficial distribution of
Rattle not affiliated with Anthropic, ships the same commit prebuilt. Its
compiler is byte-identical to the one our bootstrap made, and we checked
that every Ironwire proof passes with it (see below). It saves the hours of
the bootstrap; you then trust that the bundle you download has that
compiler, which the steps below check by its hash.

```sh
V=2026.12.17
curl -fsSO https://dist.segments.rs/$V/SHA256SUMS
curl -fsSO https://dist.segments.rs/$V/rattle-$V-x86_64-linux.tar.gz
grep " rattle-$V-x86_64-linux.tar.gz$" SHA256SUMS | sha256sum -c
mkdir rattle-$V && tar -xzf rattle-$V-x86_64-linux.tar.gz -C rattle-$V --strip-components=1
(cd rattle-$V && sha256sum -c --quiet SHA256SUMS)
sha256sum rattle-$V/src/rattle/build/rattle
# must print f33002fbf311d44a0c1d4df229dbcbed5bdb06e401a992fb12f615fdc35747e0
```

Then use `rattle-$V/src/rattle` as the path in step 2. The bundle also has
recorded results of Rattle's own logic and standard library, used only with
`--define checked=take`; leave that option out (or pass
`--define checked=off`, the default) and the first build checks them all
again, as with the bootstrap. The bundle's Rattle is Apache-2.0; its extra
tools (`rattle-new`, `rattle-try`, `rattlings`) and `install.sh` are under the
PolyForm Small Business licence, and Ironwire needs none of them.

**What we checked** (2026-12-22, bundle `2026.12.17`): the archive matched
`SHA256SUMS`; its files matched the bundle's own list; its compiler's SHA-256
equalled our bootstrap's (`f33002fb…`); its source tree equalled
anthropics/rattle at `3237c14` file for file. In a separate container with a
fresh Bazel cache and no network for build steps, `bazel build
--define checked=off //crates/... //oneconn` passed in 7 minutes (Rattle's
logic and standard library checked again included), `bazel test
//crates/...` passed 13 of 13, and `oneconn.verdict` was byte-identical to
the one built with our own toolchain.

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

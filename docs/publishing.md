# Publishing the crates on crates.io

Three crates of `framework/` go to crates.io, in this order, all with the
version of the tag:

| Crate | What it is |
|---|---|
| `ironwire-core` | Safe Rust calls to the proven core, through `libironwire_core.so` |
| `ironwire-web` | The web framework on that core |
| `ironwire-test` | Tests an `ironwire-web` application without a socket |

The other crates of `framework/` keep `publish = false` for now.

## The prebuilt core in the package

`ironwire-core` links `libironwire_core.so`, which Rattle builds and cargo
cannot. So its package on crates.io brings two files that are not in git
(`.gitignore` leaves them out):

- `prebuilt/x86_64-linux/libironwire_core.so`, from the release asset
  `ironwire-core-<version>-x86_64-linux.tar.gz` of the same tag, which
  `scripts/build-core.sh` made from that tag;
- `prebuilt/lib.rt`, a copy of `ffi/src/lib.rt` at that tag, so that the
  crate can check that the library was built from the same interface.

`build.rs` uses `IRONWIRE_CORE_LIB_DIR` when it is set, as in the
repository, and otherwise the prebuilt library, on x86_64 Linux only. On
any other system the crate does not build without `IRONWIRE_CORE_LIB_DIR`.
The library needs glibc 2.34 or later, and nothing but libc.

## Steps

1. Tag the version and build the core from the tag with
   `scripts/build-core.sh`. Put `framework/core-lib/libironwire_core.so`,
   `native.tsv` and `calls.tsv` in `ironwire-core-<version>-x86_64-linux.tar.gz`,
   attach it to the release, and pin its SHA-256 in `scripts/fetch-core.sh`.
2. On a clean clone of the tag, put the two files in place, from the
   release asset (check its SHA-256 against the release notes first):

   ```sh
   mkdir -p framework/ironwire-core/prebuilt/x86_64-linux
   tar xzf ironwire-core-<version>-x86_64-linux.tar.gz -C /tmp
   cp /tmp/core-lib/libironwire_core.so framework/ironwire-core/prebuilt/x86_64-linux/
   cp ffi/src/lib.rt framework/ironwire-core/prebuilt/lib.rt
   ```

3. Check the packages, on x86_64 Linux, where cargo can build them:

   ```sh
   cd framework
   env -u IRONWIRE_CORE_LIB_DIR cargo publish --dry-run --allow-dirty \
     -p ironwire-core -p ironwire-web -p ironwire-test
   ```

4. The owner of the crates logs in with their own token, typed in their own
   terminal (`cargo login`), and publishes the three in one command; cargo
   puts them in order. On another system than Linux, add `--no-verify`,
   since cargo cannot build `ironwire-core` there:

   ```sh
   cargo publish -p ironwire-core -p ironwire-web -p ironwire-test
   ```

A published version cannot be deleted, only yanked, so check the names and
the version before step 4.

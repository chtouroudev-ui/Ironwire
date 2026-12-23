# What stays the same between versions

This is for those who build on the Rust crates of [`framework/`](../framework/README.md). A version is a
tag of this repository, and holds for all of them. `ironwire-core`, `ironwire-web` and `ironwire-test`
are the ones for crates.io ([publishing.md](publishing.md)), with the version of the tag.

## The rule

Before 1.0, and there is no plan for a 1.0 yet:

- **`0.x.y` to `0.x.z`**: your program still compiles and does what it did, unless a weakness could not
  be closed in another way. The change log then says so first.
- **`0.x` to `0.y`**: something public may have changed. Each change has an entry under **Changed** or
  **Removed** in [`CHANGELOG.md`](../CHANGELOG.md), and [`upgrading.md`](upgrading.md) shows what to
  write in its place.

Where it can be done, an item is `#[deprecated]` for one `0.x` before it goes away.

## What the rule is about

- Every item in [`framework/api/`](../framework/api/), one file for each crate. The files are written by
  a program from the code, and CI fails when they differ. So a change to what is public shows in the pull
  request that makes it.
  A new field in a `Config` is no breaking change: end yours with `..Config::default()`.
- The names of the features of the crates, the names of the settings (`IRONWIRE_…` and the others in
  [framework/README.md](../framework/README.md)) and what they mean.
- The tables that `migrations` make: a new version changes them with a migration, never with your data
  lost.

## What it is not about

- **HTTP/3** (the feature `http3`): it is an experiment, on a crate that calls itself one.
- **`ironwire-core`**: use `ironwire-web`. Its interface to the proven library changes with `ffi/`, and
  it refuses a library from another version.
- **The crates that show through**, such as `http`, `sqlx`, `sea-orm` and `async-graphql`. A new major
  version of one of them is a `0.y` here.
- The text of errors and logs, the exact time of anything, default limits that only get stricter towards
  a client that misuses the server, and the compiler: `framework/rust-toolchain.toml` names a nightly
  one, and a newer one may be needed at any time.
- The crates in Rattle. Their promise is their contract, and [the cards](cards/) show it for each
  version.

## For those who change Ironwire

Run `scripts/api.sh` after a change to a public item and commit what it writes. Something removed or
changed needs a line in `CHANGELOG.md` and a section in `upgrading.md`. What is `pub` only because another
crate here needs it gets `#[doc(hidden)]`: it is then in no file of `framework/api/`, and no promise.

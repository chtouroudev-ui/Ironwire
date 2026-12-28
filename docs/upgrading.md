# To a newer version

What to change in your program, for each version that needs it. [`CHANGELOG.md`](../CHANGELOG.md) has all
that is new, and [stability.md](stability.md) what a version promises.

For each version: take the tag, and the core of the same tag with `scripts/fetch-core.sh` or
`scripts/build-core.sh`. A core from another version is refused at the first call. Then compile, run your
tests, and let `migrations` run before the new version takes requests.

## From 0.15 to the next version

Nothing has to change. The proven core is inside your program now, so you can remove what helped to find it: the `build.rs` of an
application from the template, `${IRONWIRE}/core-lib/libironwire_core.so` from the `cp` in its `Dockerfile`, and `LD_LIBRARY_PATH`.

If you put another core next to a program without a build, or run it where `memfd_create` or `/proc` is not allowed, build with
`IRONWIRE_CORE_LINK=dynamic` and [keep them](../framework/README.md#one-file-to-copy).

## From 0.14 to 0.15

Few programs have to change:

- A handler with two arguments that take the body does not compile any more: the second one always found it empty. Take one `Json`, with a
  struct that has all fields.
- An argument of your own that takes the body should say so with `const TAKES_BODY: bool = true;` in its `FromRequest`.
- `/ready` answers from a check that can be a second old. A test that breaks a dependency and asks at once has to wait that long.
- A text with U+0000 for PostgreSQL is a 422, and was a 500.
- With `OIDC_LOGOUT_URL`, `POST /logout` is a 200 with a page that goes on to the provider, and was a 303. A test that reads its `Location`
  has to change.
- `log_layer`, `upgrade::is_https` and `trace::{Tracer, set_tracer, adopt, inject}` of `ironwire-web` still compile, but are no promise any
  more: do not begin to use them.
- An application from the template whose container image does not build since 0.13 needs [what 0.13 asks for](#from-012-to-013).

The tables of the modules that were there in 0.14 have not changed. Those of `ironwire-audit` are new in this version: whoever tried it from
`main` before 28 December 2026 deletes them, and migrates again.

## From 0.13 to 0.14

Nothing to change: no public item went away or changed.

An application from the template keeps the PostgreSQL that its `compose.yaml` names. To move it from
`postgres:17.6-alpine` to `postgres:17.12-alpine`, change that line and start it again: the same volume opens.
Another major version, such as 18, needs a migration of the data and is not described here yet.

## From 0.12 to 0.13

`ironwire-core` checks that the library was built from the same `ffi/src/lib.rt`, so the build of a container
image needs that file too. An application from the template needs one more folder in its `compose.yaml`, next
to `ironwire`, with the path of your clone:

```yaml
additional_contexts: { ironwire: "/path/to/Ironwire/framework", interface: "/path/to/Ironwire/ffi" }
```

and one more line in its `Dockerfile`, after the one with `COPY --from=ironwire`:

```dockerfile
COPY --from=interface src/lib.rt ${IRONWIRE}/../ffi/src/lib.rt
```

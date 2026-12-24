# To a newer version

What to change in your program, for each version that needs it. [`CHANGELOG.md`](../CHANGELOG.md) has all
that is new, and [stability.md](stability.md) what a version promises.

For each version: take the tag, and the core of the same tag with `scripts/fetch-core.sh` or
`scripts/build-core.sh`. A core from another version is refused at the first call. Then compile, run your
tests, and let `migrations` run before the new version takes requests.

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

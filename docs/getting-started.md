# Getting started

From a clone of this repository to a service of your own, with a database,
tests and a container image. **The framework is unproven**; only the HTTP core
under it is proven. See [trust.md](trust.md).

You need x86-64 Linux with AVX2, Docker with Compose, a C linker (`gcc`),
`curl`, and [rustup](https://rustup.rs), which fetches the right compiler by
itself. `scripts/test-guide.sh` runs the commands below as they are written.

## 1. The proven core

The framework calls it as a shared library, `framework/core-lib/libironwire_core.so`.
The quick way, with no Bazel and no Rattle, on Linux x86-64 with glibc 2.34
or later, is to fetch the one attached to the latest release:

```sh
scripts/fetch-core.sh
```

It checks the file's SHA-256 against the one written in the script. The
library was built by `scripts/build-core.sh` from the release's tag, with every
proof checked. It only fits a checkout whose `ffi/src/lib.rt` is the release's:
the script refuses otherwise, and so does `ironwire-core` at its first call.

To build it yourself instead, which takes Bazel and a Rattle toolchain, as
[setup.md](setup.md) says:

```sh
scripts/build-core.sh
```

Build it again after any change in `ffi/` or `crates/`.

## 2. A new application

From the top folder of this repository:

```sh
scripts/new-app.sh ../notes
cd ../notes
```

This copies `framework/starter`, gives it the name of its folder, and writes
new passwords for the database into `.env`. The application uses the crates of
your clone, so leave that where it is.

## 3. Its tests

Start a PostgreSQL, which listens on 127.0.0.1 only, and run the tests. Each
makes a database of its own on that server, and deletes it. They sign in as
`tests`; the application is `app`, which can only use its own database:

```sh
docker compose up --wait db
set -a; . ./.env; set +a
cargo test
```

## 4. Run it

```sh
cargo run
```

It creates its tables at the start. In another terminal:

```sh
curl -i -H 'Content-Type: application/json' -d '{"title": "Milk"}' http://127.0.0.1:8080/notes
curl http://127.0.0.1:8080/notes/1
curl -X PUT -H 'Content-Type: application/json' -d '{"title": "Milk", "text": "2 litres"}' http://127.0.0.1:8080/notes/1
curl http://127.0.0.1:8080/notes
curl -X DELETE http://127.0.0.1:8080/notes/1
curl http://127.0.0.1:8080/ready
```

A request that makes no sense gets a 4xx that says why:

```sh
curl -H 'Content-Type: application/json' -d '{"title": ""}' http://127.0.0.1:8080/notes
```

Ctrl-C stops it, once it has answered the requests in flight.

## 5. In a container

```sh
docker compose up --build --wait app
curl --retry 20 --retry-all-errors http://127.0.0.1:8080/ready
```

The image has the program, the core and the C library, and no shell. It runs as
the user 65532, not root, with a read-only file system and without any
capability. Port 8080 is on 127.0.0.1 only: before you let others in, put a
reverse proxy with HTTPS before it, as [deploy/](../deploy/README.md) does. All
connections then have one address, so `compose.yaml` sets no limit for each: let
the proxy limit its clients.

```sh
docker compose down
```

This keeps the data. `docker compose down --volumes` deletes it too.

## 6. Make it yours

- `src/note.rs` has the table, its migration and the handlers. To add a table,
  copy it, and add its migration and its routes in `src/lib.rs`.
- [framework/README.md](../framework/README.md) explains the rest: arguments,
  errors, middleware, transactions, sign-in, calls and events between services,
  traces.

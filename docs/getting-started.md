# Getting started

From an empty folder to a service of your own on a server, with a database, tests, a
container image and HTTPS. **The framework is unproven**; only the HTTP core
under it is proven. See [trust.md](trust.md).

You need x86-64 Linux with AVX2, Docker with Compose, a C linker (`gcc`),
`curl`, and [rustup](https://rustup.rs), which fetches the right compiler by
itself. `scripts/test-guide.sh` runs the commands below as they are written, but for
those of [On a server](#8-on-a-server), which need one.

```
git clone https://github.com/chtouroudev-ui/Ironwire.git
cd Ironwire
```

## 1. The proven core

The framework calls it as a shared library, `framework/core-lib/libironwire_core.so`, which the build puts
into your program.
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

## 6. A route of your own

The number of notes, at `/stats`. A handler takes what it needs as arguments, and
`?` turns an error of the database into a 500 that says nothing about it:

```sh
cat > src/stats.rs << 'EOF'
//! Numbers about the notes.

use ironwire_data::{DataError, Database, sqlx};
use ironwire_web::{AppError, Json, State};
use serde::Serialize;

#[derive(Serialize)]
pub struct Stats {
    notes: i64,
}

pub async fn show(State(db): State<Database>) -> Result<Json<Stats>, AppError> {
    let count = sqlx::query_scalar("SELECT count(*) FROM notes").fetch_one(&db).await;
    Ok(Json(Stats { notes: count.map_err(DataError::from)? }))
}
EOF
sed -i 's|^mod note;|mod note;\nmod stats;|; s|^        .ready_check|        .route("/stats", get(stats::show))\n&|' src/lib.rs
```

The last line adds `mod stats;` and `.route("/stats", get(stats::show))` to
`src/lib.rs`. A test of it, without a network, on a database of its own:

```sh
cat >> tests/api.rs << 'EOF'

#[tokio::test]
async fn counts_the_notes() {
    let (test, client) = start().await;
    client.post("/notes").json(&json!({ "title": "Milk" })).send().await;
    assert_eq!(client.get("/stats").send().await.json::<Value>(), json!({ "notes": 1 }));
    test.remove().await;
}
EOF
docker compose up --wait db
cargo test
```

- `src/note.rs` has a table with its migration and handlers. To add a table, copy
  it, and add its migration and its routes in `src/lib.rs`. A migration that has
  run somewhere never changes again.
- [framework/README.md](../framework/README.md) explains the rest: arguments,
  errors, middleware, transactions, sign-in, calls and events between services,
  traces.

## 7. With HTTPS

`compose.yaml` can put [Caddy](https://caddyserver.com) in front of it, which does
the HTTPS. On this machine it signs its certificate itself, so `curl` needs `-k`:

```sh
docker compose --profile https up --build --wait
curl -k --retry 20 --retry-all-errors --fail https://localhost:8443/stats
```

## 8. On a server

The server needs Docker with Compose and a name in the DNS that leads to it, and
port 443 open. It needs no Rust and no copy of this repository: build the image
here, and take it there with four files. In place of `you@example.org`, write your
own:

```
docker save notes | ssh you@example.org docker load
ssh you@example.org mkdir -p notes
scp compose.yaml Caddyfile roles.sh .env you@example.org:notes/
```

There, add these lines to `notes/.env`, with the name of your server. **From then on
everybody can reach the application**, so read [trust.md](trust.md) first, and give
it [sign-in](../framework/README.md#sign-in) if not everybody may use it:

```
SITE=example.org
PUBLISH=0.0.0.0
HTTPS_PORT=443
```

Then, in the folder `notes` on the server:

```
docker compose --profile https up --wait --no-build
```

Caddy gets a certificate for the name from Let's Encrypt, and renews it. All starts
again with the machine. For a new version, build the image here, take it there as
before, and run the same command: the old one answers what it has begun, and then
the new one starts, so there are some seconds without an answer.

## 9. A copy of the data

Without one, the data is gone with the disk. This writes all of it to a file, while
the application runs, and reads it back:

```sh
docker compose exec -T db pg_dump -U postgres -Fc notes > notes.dump
docker compose exec -T db pg_restore -U postgres --clean --if-exists --single-transaction -d notes < notes.dump
```

Let the server do the first one each night, keep the file on another machine, and
try the second one before you need it. The file has all the data, so protect it
like the database. Compose takes the name of the database from that of the
application: here `notes`.
